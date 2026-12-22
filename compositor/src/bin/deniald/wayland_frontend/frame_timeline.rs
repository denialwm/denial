//! Generic compositor-issued exact frame grants.
//!
//! This protocol does not create a new kind of window. It only constrains
//! when a buffer commit on an ordinary `wl_surface` is eligible to enter the
//! existing scene and KMS pipeline.

use denial_stagecraft::fast_map::{FastHashMap as HashMap, FastHashSet as HashSet};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU8, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use denial_core::topology::OutputId;
use smithay::output::Output;
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId, ObjectId};
use smithay::reexports::wayland_server::protocol::{wl_output::WlOutput, wl_surface::WlSurface};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::wayland::compositor::with_states;
use smithay::wayland::compositor::{Blocker, BlockerState};
use smithay::wayland::seat::WaylandFocus;
use tracing::{debug, info, warn};

use super::super::frame_scheduler::FrameTick;
use super::{RuntimeState, WaylandFrontend};

pub mod protocol {
    pub mod server {
        #![allow(
            dead_code,
            non_camel_case_types,
            non_upper_case_globals,
            non_snake_case,
            unused_imports,
            unused_unsafe,
            unused_variables,
            clippy::all,
            missing_docs
        )]

        use wayland_server;
        use wayland_server::protocol::*;

        pub mod __interfaces {
            use wayland_server::backend as wayland_backend;
            use wayland_server::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocol/denial-frame-timeline-v1.xml");
        }
        use self::__interfaces::*;

        wayland_scanner::generate_server_code!("protocol/denial-frame-timeline-v1.xml");
    }
}

use protocol::server::{
    denial_frame_timeline_manager_v1::{self, DenialFrameTimelineManagerV1},
    denial_output_frame_timeline_v1::{self, DenialOutputFrameTimelineV1},
    denial_surface_frame_timeline_v1::{self, DenialSurfaceFrameTimelineV1},
};

const MAX_LIVE_GRANTS: usize = 64;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct FrameToken {
    epoch: u64,
    sequence: u64,
}

#[derive(Clone, Debug)]
struct GrantRecord {
    output: OutputId,
    latch_output_sequence: u64,
    latch_deadline: Instant,
    /// The subscription whose buffer is on a direct plane, and that buffer's
    /// latch for this grant (`direct_latch`).
    direct: Option<(ObjectId, Instant)>,
    ready_commits: u32,
    missed_commits: u32,
    configure_discards: u32,
}

/// A buffer on a direct plane needs nothing rendered: it makes a flip until
/// the commit for that flip enters KMS, the submit lead before it. That is
/// the latch of its grant, by rule, and what the grant tells its client.
fn direct_latch(flip: Instant, submit_lead: Duration) -> Instant {
    flip.checked_sub(submit_lead).unwrap_or(flip)
}

/// The tick of the game's grant passed without a frame to render, and its
/// buffer can still make that tick's flip. The game's next grant stays here
/// until that buffer is rendered or its latch passes. Other subscriptions
/// keep their normal phase.
#[derive(Debug)]
struct OpenDirectSlot {
    tick: FrameTick,
    /// The latch: the tick's flip less the submit lead.
    until: Instant,
    previous: FrameToken,
    subscription: ObjectId,
    successor: GrantEvent,
}

#[derive(Clone, Copy, Debug)]
struct GrantEvent {
    token: FrameToken,
    latch: Duration,
    target: Duration,
    period: Duration,
}

impl GrantEvent {
    fn send(self, subscription: &mut OutputSubscription) {
        let (epoch_hi, epoch_lo) = split_u64(self.token.epoch);
        let (sequence_hi, sequence_lo) = split_u64(self.token.sequence);
        let (latch_hi, latch_lo) = split_u64(self.latch.as_secs());
        let (target_hi, target_lo) = split_u64(self.target.as_secs());
        let (period_hi, period_lo) =
            split_u64(u64::try_from(self.period.as_nanos()).unwrap_or(u64::MAX));
        subscription.resource.grant(
            epoch_hi,
            epoch_lo,
            sequence_hi,
            sequence_lo,
            latch_hi,
            latch_lo,
            self.latch.subsec_nanos(),
            target_hi,
            target_lo,
            self.target.subsec_nanos(),
            period_hi,
            period_lo,
        );
        subscription.grants.insert(self.token);
    }
}

#[derive(Clone, Copy, Debug)]
enum FrameTerminal {
    Presented,
    IntentionallySkipped,
    MissedDeadline,
    DiscardedByConfigure,
    AbortedByEpoch,
    AbortedByDisarm,
}

impl FrameTerminal {
    const fn name(self) -> &'static str {
        match self {
            Self::Presented => "presented",
            Self::IntentionallySkipped => "intentionally_skipped",
            Self::MissedDeadline => "missed_deadline",
            Self::DiscardedByConfigure => "discarded_by_configure",
            Self::AbortedByEpoch => "aborted_by_epoch",
            Self::AbortedByDisarm => "aborted_by_disarm",
        }
    }
}

#[derive(Debug)]
struct OutputSubscription {
    resource: DenialOutputFrameTimelineV1,
    output: Option<OutputId>,
    active: bool,
    announced_epoch: Option<u64>,
    grants: HashSet<FrameToken>,
}

#[derive(Clone, Copy, Debug)]
struct OutputCadence {
    sequence: u64,
    nominal_interval: Duration,
}

/// One output's current epoch. Epoch values come from one counter, so a value
/// names exactly one output generation; sequences are global as well.
#[derive(Debug)]
struct OutputEpoch {
    epoch: u64,
    guard: Arc<AtomicU64>,
}

#[derive(Debug)]
pub(super) struct FrameTimelineManager {
    _global: GlobalId,
    last_epoch: u64,
    next_sequence: u64,
    subscriptions: HashMap<ObjectId, OutputSubscription>,
    grants: HashMap<FrameToken, GrantRecord>,
    cadence: HashMap<OutputId, OutputCadence>,
    epochs: HashMap<OutputId, OutputEpoch>,
    /// The rates each output switches between without a modeset (mHz, the
    /// user's first); only outputs with more than one.
    refresh_rates: HashMap<OutputId, Vec<u32>>,
    /// The frame rate each surface's content is made at (mHz).
    frame_rates: HashMap<ObjectId, (WlSurface, u32)>,
    /// Window surfaces whose clients take a CPU floor (`cpu_floor`), by
    /// surface.
    cpu_floors: HashMap<ObjectId, CpuFloorTarget>,
    /// The window surface that has keyboard focus, and the process that
    /// owns its window.
    focused_root: Option<WlSurface>,
    focused_pid: Option<libc::pid_t>,
    cpu_floors_checked: Option<Instant>,
    /// The focused fullscreen window, whose threads have the floors its
    /// frames demand (`cpu_scheduling::game_started`).
    game: Option<GameWindow>,
    next_game: u64,
    open_direct: Option<OpenDirectSlot>,
    expired_tokens_scratch: Vec<FrameToken>,
}

/// How often the CPU floors follow focus, interaction and the frames made.
const CPU_FLOOR_INTERVAL: Duration = Duration::from_millis(100);

/// A window surface whose client passes a CPU floor on to the threads that
/// make its content.
#[derive(Debug)]
struct CpuFloorTarget {
    surface: WlSurface,
    resource: DenialSurfaceFrameTimelineV1,
    sent: u32,
}

/// The focused fullscreen window.
#[derive(Debug)]
struct GameWindow {
    key: u64,
    surface: WlSurface,
    /// The timeline of a client that hands over its content's threads
    /// (frame timeline v4); none for a game Denial floors itself.
    remote: Option<DenialSurfaceFrameTimelineV1>,
    /// The surface of the window whose frames are the content: the one that
    /// made the most in the last `CONTENT_SPAN`.
    content: Option<ObjectId>,
    direct_subscription: Option<(WlSurface, ObjectId)>,
    counts: HashMap<ObjectId, u32>,
    counted_since: Instant,
    /// The output's refresh period, and the frame period the content names.
    refresh: Duration,
    rate: Option<Duration>,
    /// What the window shows moves: the spans in a row in which it made
    /// `MOTION_RATE` frames a second or more, and its last frame.
    motion_spans: u32,
    last_frame: Instant,
}

/// How long the window's surfaces' frames are counted to tell its content.
const CONTENT_SPAN: Duration = Duration::from_secs(1);
/// A full-screen window that makes this many frames a second, for
/// `MOTION_SPANS` spans in a row, shows something that moves: a video or a
/// game. It keeps the screen on until it stops for `MOTION_GRACE`.
const MOTION_RATE: f64 = 10.0;
const MOTION_SPANS: u32 = 3;
const MOTION_GRACE: Duration = Duration::from_secs(2);

/// The spans in a row in which a window showed motion, after one more in
/// which it made `frames` in `counted`.
fn motion_spans(spans: u32, frames: u32, counted: Duration) -> u32 {
    if f64::from(frames) >= MOTION_RATE * counted.as_secs_f64() {
        spans.saturating_add(1)
    } else {
        0
    }
}

impl FrameTimelineManager {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        Self {
            _global: display.create_global::<RuntimeState, DenialFrameTimelineManagerV1, _>(4, ()),
            last_epoch: 0,
            next_sequence: 0,
            subscriptions: HashMap::default(),
            grants: HashMap::default(),
            cadence: HashMap::default(),
            epochs: HashMap::default(),
            refresh_rates: HashMap::default(),
            frame_rates: HashMap::default(),
            cpu_floors: HashMap::default(),
            focused_root: None,
            focused_pid: None,
            cpu_floors_checked: None,
            game: None,
            next_game: 1,
            open_direct: None,
            expired_tokens_scratch: Vec::new(),
        }
    }

    /// `output` switches between `rates` (mHz, the user's first) without a
    /// modeset; fewer than two means it does not switch.
    pub(super) fn set_refresh_rates(&mut self, output: OutputId, rates: Vec<u32>) {
        let rates = (rates.len() > 1).then_some(rates);
        if self.refresh_rates.get(&output) == rates.as_ref() {
            return;
        }
        let announced = rates.clone().unwrap_or_default();
        match rates {
            Some(rates) => self.refresh_rates.insert(output, rates),
            None => self.refresh_rates.remove(&output),
        };
        for subscription in self
            .subscriptions
            .values()
            .filter(|subscription| subscription.output == Some(output))
        {
            send_refresh_rates(&subscription.resource, &announced);
        }
    }

    /// Surfaces and the frame rate of their content (mHz).
    pub(super) fn frame_rates(&self) -> impl Iterator<Item = (&WlSurface, u32)> {
        self.frame_rates
            .values()
            .map(|(surface, rate)| (surface, *rate))
    }

    pub(super) fn has_frame_rates(&self) -> bool {
        !self.frame_rates.is_empty()
    }

    pub(super) fn has_active_subscription(&self) -> bool {
        self.subscriptions
            .values()
            .any(|subscription| subscription.active)
    }

    fn allocate_epoch(&mut self) -> u64 {
        self.last_epoch = self.last_epoch.wrapping_add(1).max(1);
        self.last_epoch
    }

    fn epoch(&mut self, output: OutputId) -> u64 {
        if let Some(current) = self.epochs.get(&output) {
            return current.epoch;
        }
        let epoch = self.allocate_epoch();
        self.epochs.insert(
            output,
            OutputEpoch {
                epoch,
                guard: Arc::new(AtomicU64::new(epoch)),
            },
        );
        epoch
    }

    fn current_epoch(&self, output: OutputId) -> Option<u64> {
        self.epochs.get(&output).map(|current| current.epoch)
    }

    /// Abort one output's grants and announce a new epoch to its armed
    /// subscriptions. Other outputs keep their epochs and grants.
    fn begin_new_epoch(&mut self, output: OutputId) {
        if self
            .open_direct
            .as_ref()
            .is_some_and(|s| s.tick.output == output)
        {
            self.open_direct = None;
        }
        let aborted = self
            .grants
            .iter()
            .filter_map(|(token, record)| (record.output == output).then_some(*token))
            .collect::<Vec<_>>();
        for token in aborted {
            self.finish(token, FrameTerminal::AbortedByEpoch);
        }
        let epoch = self.allocate_epoch();
        match self.epochs.get_mut(&output) {
            Some(current) => {
                current.epoch = epoch;
                current.guard.store(epoch, Ordering::Release);
            }
            None => {
                self.epochs.insert(
                    output,
                    OutputEpoch {
                        epoch,
                        guard: Arc::new(AtomicU64::new(epoch)),
                    },
                );
            }
        }
        self.cadence.remove(&output);
        let (epoch_hi, epoch_lo) = split_u64(epoch);
        for subscription in self
            .subscriptions
            .values_mut()
            .filter(|subscription| subscription.output == Some(output))
        {
            subscription.grants.clear();
            if subscription.active {
                subscription.resource.epoch(epoch_hi, epoch_lo);
                subscription.announced_epoch = Some(epoch);
            } else {
                subscription.announced_epoch = None;
            }
        }
        debug!(
            ?output,
            frame_epoch = epoch,
            frame_state = "epoch",
            "frame timeline epoch advanced"
        );
    }

    /// A timeline reset: every output starts a new epoch.
    fn reset(&mut self) {
        for output in self.epochs.keys().copied().collect::<Vec<_>>() {
            self.begin_new_epoch(output);
        }
    }

    fn register(&mut self, output: Option<OutputId>, resource: DenialOutputFrameTimelineV1) {
        if let Some(rates) = output.and_then(|output| self.refresh_rates.get(&output)) {
            send_refresh_rates(&resource, rates);
        }
        self.subscriptions.insert(
            resource.id(),
            OutputSubscription {
                resource,
                output,
                active: false,
                announced_epoch: None,
                grants: HashSet::default(),
            },
        );
    }

    fn set_active(&mut self, id: &ObjectId, active: bool) {
        if self
            .open_direct
            .as_ref()
            .is_some_and(|s| &s.subscription == id)
        {
            self.open_direct = None;
        }
        let Some(output) = self
            .subscriptions
            .get(id)
            .map(|subscription| subscription.output)
        else {
            return;
        };
        let epoch = output.filter(|_| active).map(|output| self.epoch(output));
        let Some(subscription) = self.subscriptions.get_mut(id) else {
            return;
        };
        subscription.active = active;
        subscription.announced_epoch = epoch;
        if let Some(epoch) = epoch {
            let (epoch_hi, epoch_lo) = split_u64(epoch);
            subscription.resource.epoch(epoch_hi, epoch_lo);
        }
        let released = std::mem::take(&mut subscription.grants);
        self.abort_unheld(released);
    }

    fn unregister(&mut self, id: &ObjectId) {
        if self
            .open_direct
            .as_ref()
            .is_some_and(|s| &s.subscription == id)
        {
            self.open_direct = None;
        }
        if let Some(subscription) = self.subscriptions.remove(id) {
            self.abort_unheld(subscription.grants);
        }
    }

    /// Disarming or destroying one subscription aborts the grants it held
    /// that are not latched yet and that no other armed subscription holds.
    /// No epoch ends, so the output's other subscriptions keep their grants.
    fn abort_unheld(&mut self, released: HashSet<FrameToken>) {
        for token in released {
            let held = self
                .subscriptions
                .values()
                .any(|subscription| subscription.active && subscription.grants.contains(&token));
            let latched = self.grants.get(&token).is_some_and(|record| {
                self.cadence
                    .get(&record.output)
                    .is_some_and(|cadence| cadence.sequence >= record.latch_output_sequence)
            });
            if !held && !latched {
                self.finish(token, FrameTerminal::AbortedByDisarm);
            }
        }
    }

    fn allocate_token(&mut self, output: OutputId) -> FrameToken {
        let Some(sequence) = self.next_sequence.checked_add(1) else {
            self.reset();
            self.next_sequence = 1;
            return FrameToken {
                epoch: self.epoch(output),
                sequence: 1,
            };
        };
        self.next_sequence = sequence;
        FrameToken {
            epoch: self.epoch(output),
            sequence,
        }
    }

    fn finish(&mut self, token: FrameToken, terminal: FrameTerminal) {
        let Some(record) = self.grants.remove(&token) else {
            return;
        };
        for subscription in self.subscriptions.values_mut() {
            subscription.grants.remove(&token);
        }
        debug!(
            frame_epoch = token.epoch,
            frame_sequence = token.sequence,
            ?record.output,
            output_sequence = record.latch_output_sequence,
            ready_commits = record.ready_commits,
            missed_commits = record.missed_commits,
            configure_discards = record.configure_discards,
            frame_state = terminal.name(),
            "frame grant reached exactly one terminal state"
        );
    }

    fn ready(&mut self, token: FrameToken) {
        if let Some(record) = self.grants.get_mut(&token) {
            record.ready_commits = record.ready_commits.saturating_add(1);
        }
    }

    fn missed(&mut self, token: FrameToken) {
        if let Some(record) = self.grants.get_mut(&token) {
            record.missed_commits = record.missed_commits.saturating_add(1);
        }
    }

    fn discarded_by_configure(&mut self, token: FrameToken) {
        if let Some(record) = self.grants.get_mut(&token) {
            record.configure_discards = record.configure_discards.saturating_add(1);
        }
    }

    pub(super) fn presented(&mut self, output: OutputId, output_sequence: u64) {
        let token = self.grants.iter().find_map(|(token, record)| {
            (record.output == output
                && record.latch_output_sequence == output_sequence
                && record.ready_commits != 0)
                .then_some(*token)
        });
        if let Some(token) = token {
            self.finish(token, FrameTerminal::Presented);
        }
    }

    fn reserve_commit(
        &self,
        pending: &PendingSurfaceTarget,
        direct: bool,
        now: Instant,
    ) -> Option<FrameTargetReservation> {
        let subscription = self.subscriptions.get(&pending.timeline)?;
        let grant = self.grants.get(&pending.token)?;
        if !subscription.active
            || subscription.output != pending.output
            || Some(grant.output) != pending.output
            || !subscription.grants.contains(&pending.token)
        {
            return None;
        }
        let mut deadline = grant.latch_deadline;
        if let Some((id, until)) = &grant.direct
            && direct
            && id == &pending.timeline
        {
            if self.cadence.get(&grant.output)?.sequence < grant.latch_output_sequence {
                deadline = *until;
            } else if let Some(slot) = self
                .open_direct
                .as_ref()
                .filter(|s| s.previous == pending.token)
            {
                deadline = slot.until;
            }
        }
        (now < deadline).then_some(FrameTargetReservation {
            token: pending.token,
            output: grant.output,
            deadline,
        })
    }

    fn close_direct_slot(&mut self, rendered: bool, now: Instant) -> bool {
        let Some(slot) = self.open_direct.take() else {
            return false;
        };
        if !rendered {
            let terminal = if self
                .grants
                .get(&slot.previous)
                .is_some_and(|g| g.ready_commits != 0 || g.missed_commits != 0)
            {
                FrameTerminal::MissedDeadline
            } else {
                FrameTerminal::IntentionallySkipped
            };
            self.finish(slot.previous, terminal);
        }
        // A grant whose latch has passed is never handed out.
        if self
            .grants
            .get(&slot.successor.token)
            .and_then(|grant| grant.direct.as_ref())
            .is_some_and(|(_, latch)| now < *latch)
            && let Some(sub) = self.subscriptions.get_mut(&slot.subscription)
            && sub.active
            && sub.announced_epoch == Some(slot.successor.token.epoch)
        {
            slot.successor.send(sub);
            return true;
        }
        false
    }

    fn expire_at_latch(
        &mut self,
        output: OutputId,
        output_sequence: u64,
        keep: Option<FrameToken>,
    ) {
        let mut due = std::mem::take(&mut self.expired_tokens_scratch);
        due.clear();
        due.extend(self.grants.iter().filter_map(|(token, record)| {
            (record.output == output
                && record.latch_output_sequence <= output_sequence
                && Some(*token) != keep)
                .then_some(*token)
        }));
        for token in due.drain(..) {
            let Some(record) = self.grants.get(&token) else {
                continue;
            };
            let terminal = if record.latch_output_sequence < output_sequence {
                Some(FrameTerminal::MissedDeadline)
            } else if record.ready_commits != 0 {
                None
            } else if record.missed_commits != 0 {
                Some(FrameTerminal::MissedDeadline)
            } else if record.configure_discards != 0 {
                Some(FrameTerminal::DiscardedByConfigure)
            } else {
                Some(FrameTerminal::IntentionallySkipped)
            };
            if let Some(terminal) = terminal {
                self.finish(token, terminal);
            } else {
                debug!(
                    frame_epoch = token.epoch,
                    frame_sequence = token.sequence,
                    ?output,
                    output_sequence,
                    frame_state = "latched",
                    "frame grant entered the ordinary output composition"
                );
            }
        }
        self.expired_tokens_scratch = due;
    }

    fn publish(
        &mut self,
        tick: FrameTick,
        latch: Duration,
        target: Duration,
        direct: Option<(ObjectId, Duration)>,
        unused: bool,
    ) -> usize {
        let cadence_changed = self
            .cadence
            .get(&tick.output)
            .is_some_and(|cadence| cadence_changed(*cadence, tick));
        if cadence_changed {
            self.begin_new_epoch(tick.output);
        }
        // An output or session reconfiguration can skip the timer wake.
        // Never send an older deferred grant after announcing a new one.
        if self
            .open_direct
            .as_ref()
            .is_some_and(|s| s.tick.output == tick.output)
        {
            self.close_direct_slot(false, tick.render_deadline);
        }
        self.cadence.insert(
            tick.output,
            OutputCadence {
                sequence: tick.sequence,
                nominal_interval: tick.nominal_interval,
            },
        );
        // The grant this tick latches stays open for the direct buffer when
        // the tick renders nothing: until this tick's flip less the lead.
        let previous = direct
            .as_ref()
            .filter(|_| unused && self.open_direct.is_none())
            .and_then(|(id, lead)| {
                self.grants.iter().find_map(|(token, record)| {
                    let (owner, _) = record.direct.as_ref()?;
                    (record.output == tick.output
                        && record.latch_output_sequence == tick.sequence
                        && record.ready_commits == 0
                        && record.missed_commits == 0
                        && record.configure_discards == 0
                        && owner == id
                        && self.subscriptions.get(id)?.grants.contains(token))
                    .then_some((*token, direct_latch(tick.presentation_target, *lead)))
                })
            });
        self.expire_at_latch(tick.output, tick.sequence, previous.map(|(token, _)| token));

        let Some(latch_output_sequence) = tick.sequence.checked_add(1) else {
            self.begin_new_epoch(tick.output);
            return 0;
        };
        let token = self.allocate_token(tick.output);
        // The new grant's flip is the one after this tick's.
        let flip = tick
            .presentation_target
            .checked_add(tick.nominal_interval)
            .unwrap_or(tick.presentation_target);
        self.grants.insert(
            token,
            GrantRecord {
                output: tick.output,
                latch_output_sequence,
                latch_deadline: tick.presentation_target,
                direct: direct
                    .as_ref()
                    .map(|(id, lead)| (id.clone(), direct_latch(flip, *lead))),
                ready_commits: 0,
                missed_commits: 0,
                configure_discards: 0,
            },
        );

        let event = GrantEvent {
            token,
            latch,
            target,
            period: tick.nominal_interval,
        };
        // What the direct plane's client is told: the same grant, with the
        // latch its buffer has.
        let direct = direct.map(|(id, lead)| {
            let event = GrantEvent {
                latch: target.saturating_sub(lead),
                ..event
            };
            (id, event)
        });
        let mut sent = 0usize;
        for (id, subscription) in &mut self.subscriptions {
            if !subscription.active || subscription.output != Some(tick.output) {
                continue;
            }
            if subscription.announced_epoch != Some(token.epoch) {
                let (hi, lo) = split_u64(token.epoch);
                subscription.resource.epoch(hi, lo);
                subscription.announced_epoch = Some(token.epoch);
                sent += 1;
            }
            match &direct {
                Some((owner, successor)) if id == owner => {
                    if let Some((previous, until)) = previous {
                        self.open_direct = Some(OpenDirectSlot {
                            tick,
                            until,
                            previous,
                            subscription: id.clone(),
                            successor: *successor,
                        });
                        continue;
                    }
                    successor.send(subscription);
                }
                // The client's other timelines of this output name the same
                // latch, so a client that paces its frames by one of them
                // wakes for the deadline its buffer has. Only the timeline
                // its buffer targets can fill the open slot.
                Some((owner, event)) if id.same_client_as(owner) => event.send(subscription),
                _ => event.send(subscription),
            }
            sent += 1;
        }

        if self.grants.len() > MAX_LIVE_GRANTS {
            let minimum = self
                .grants
                .keys()
                .map(|token| token.sequence)
                .min()
                .unwrap_or(0);
            if let Some(token) = self
                .grants
                .keys()
                .copied()
                .find(|token| token.sequence == minimum)
            {
                self.finish(token, FrameTerminal::AbortedByEpoch);
            }
        }

        debug!(
            frame_epoch = token.epoch,
            frame_sequence = token.sequence,
            ?tick.output,
            latch_ns = duration_nanos(latch),
            target_ns = duration_nanos(target),
            period_ns = u64::try_from(event.period.as_nanos()).unwrap_or(u64::MAX),
            frame_state = "granted",
            subscribers = sent,
            "published frame grant"
        );
        sent
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct OutputTimelineUserData {
    _output: Option<OutputId>,
}

#[derive(Clone, Debug)]
pub(super) struct SurfaceTimelineUserData {
    surface: WlSurface,
}

#[derive(Clone, Debug)]
struct PendingSurfaceTarget {
    token: FrameToken,
    timeline: ObjectId,
    output: Option<OutputId>,
    rejection: Option<TargetRejection>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FrameTargetReservation {
    token: FrameToken,
    output: OutputId,
    pub(super) deadline: Instant,
}

#[derive(Debug, Default)]
struct SurfaceTimelineState {
    owner: Option<ObjectId>,
    pending: Option<PendingSurfaceTarget>,
    last_consumed: Option<FrameToken>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TargetError {
    InvalidIdentity,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TargetRejection {
    InvalidIdentity,
    InactiveTimeline,
    WrongOutput,
    Regression,
}

impl TargetRejection {
    const fn name(self) -> &'static str {
        match self {
            Self::InvalidIdentity => "invalid_identity",
            Self::InactiveTimeline => "inactive_timeline",
            Self::WrongOutput => "wrong_output",
            Self::Regression => "target_regression",
        }
    }
}

fn lock_surface_state(
    state: &Mutex<SurfaceTimelineState>,
) -> std::sync::MutexGuard<'_, SurfaceTimelineState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl WaylandFrontend {
    /// The frame rates fullscreen windows' surfaces ask their outputs for
    /// (`set_frame_rate`): for each output, the highest.
    pub(crate) fn refresh_votes(&mut self) -> Vec<(OutputId, u32)> {
        if !self.frame_timeline.has_frame_rates() {
            return Vec::new();
        }
        self.frame_timeline
            .frame_rates
            .retain(|_, (surface, _)| surface.is_alive());
        let mut votes: Vec<(OutputId, u32)> = Vec::new();
        for (surface, rate) in self.frame_timeline.frame_rates() {
            let Some(output) = self.fullscreen_output_of(surface) else {
                continue;
            };
            match votes.iter_mut().find(|(id, _)| *id == output) {
                Some((_, highest)) => *highest = (*highest).max(rate),
                None => votes.push((output, rate)),
            }
        }
        votes
    }

    /// The output `surface`'s window fills as a fullscreen window, when it
    /// is one and is shown.
    fn fullscreen_output_of(&self, surface: &WlSurface) -> Option<OutputId> {
        let root = root_surface(surface);
        let window = self
            .space
            .elements()
            .find(|window| window.wl_surface().as_deref() == Some(&root))?;
        if !self.managed_window_presentation(window).fullscreen
            || self.surface_is_minimized(&root.id())
        {
            return None;
        }
        let geometry = self.space.element_geometry(window)?;
        let center = geometry.loc + geometry.size.downscale(2).to_point();
        self.outputs
            .iter()
            .find(|entry| entry.logical_geometry.contains(center))
            .map(|entry| entry.id)
    }


    /// Keyboard focus moved to `surface`, whose window process `pid` owns,
    /// or to no client surface.
    pub(super) fn cpu_floor_focus(
        &mut self,
        surface: Option<&WlSurface>,
        pid: Option<libc::pid_t>,
    ) {
        self.frame_timeline.focused_root = surface.map(root_surface);
        self.frame_timeline.focused_pid = pid;
        self.frame_timeline.cpu_floors_checked = None;
    }

    /// Whether frames of the window `surface` belongs to are a game's.
    /// The window the CPU floors treat as a game: its key for the CPU hints
    /// and its root surface.
    pub(super) fn game_window(&self) -> Option<(u64, &WlSurface)> {
        self.frame_timeline
            .game
            .as_ref()
            .map(|game| (game.key, &game.surface))
    }

    /// The focused full-screen window while what it shows moves, and until
    /// when it holds the screen on without another frame.
    pub(super) fn fullscreen_motion(&self, now: Instant) -> Option<(&WlSurface, Instant)> {
        let game = self.frame_timeline.game.as_ref()?;
        let until = game.last_frame + MOTION_GRACE;
        (game.motion_spans >= MOTION_SPANS && now < until).then_some((&game.surface, until))
    }

    /// The root surface of the window with keyboard focus.
    pub(super) fn focused_root(&self) -> Option<&WlSurface> {
        self.frame_timeline.focused_root.as_ref()
    }

    pub(super) fn counts_game_frames(&self, surface: &WlSurface) -> bool {
        self.frame_timeline
            .game
            .as_ref()
            .is_some_and(|game| game.surface == root_surface(surface))
    }

    /// A frame of the window `surface` belongs to is ready. Call it when the
    /// frame is ready, not when it is committed: see
    /// `count_game_frame_when_ready`.
    pub(super) fn count_game_frame(&mut self, surface: &WlSurface) {
        let root = root_surface(surface);
        let Some(game) = self
            .frame_timeline
            .game
            .as_mut()
            .filter(|game| game.surface == root)
        else {
            return;
        };
        let now = Instant::now();
        let id = surface.id();
        *game.counts.entry(id.clone()).or_default() += 1;
        game.last_frame = now;
        let counted = now.duration_since(game.counted_since);
        if counted >= CONTENT_SPAN {
            let held = game.motion_spans >= MOTION_SPANS;
            game.motion_spans =
                motion_spans(game.motion_spans, game.counts.values().sum(), counted);
            if held != (game.motion_spans >= MOTION_SPANS) {
                info!(moving = !held, "game: full-screen motion");
            }
            game.content = game
                .counts
                .iter()
                .max_by_key(|(_, count)| **count)
                .map(|(surface, _)| surface.clone());
            game.counts.clear();
            game.counted_since = now;
        }
        let content = game.content.get_or_insert(id.clone());
        if *content == id {
            crate::cpu_scheduling::game_frame(game.key, now, game.refresh, game.rate);
        }
    }

    /// Follows which window is a game, passes a remote game's thread clamps
    /// on, and gives each window surface's client the focused application's
    /// floor while the user interacts with its window. Runs on every frame;
    /// does most of its work every `CPU_FLOOR_INTERVAL`.
    pub(crate) fn update_cpu_floors(&mut self) {
        if let Some(game) = &self.frame_timeline.game
            && let Some(resource) = &game.remote
            && let Some(floors) = crate::cpu_scheduling::game_floors(game.key)
        {
            for clamp in floors {
                resource.thread_floor(clamp.thread, clamp.floor, clamp.ceiling);
            }
        }
        let now = Instant::now();
        if self
            .frame_timeline
            .cpu_floors_checked
            .is_some_and(|checked| now.duration_since(checked) < CPU_FLOOR_INTERVAL)
        {
            return;
        }
        self.frame_timeline.cpu_floors_checked = Some(now);
        self.update_game();
        crate::cpu_scheduling::paced_content(self.frame_timeline.game.is_some());
        if self.frame_timeline.cpu_floors.is_empty() {
            return;
        }
        let Some(focused_floor) = crate::cpu_scheduling::focused_floor() else {
            return;
        };
        self.frame_timeline
            .cpu_floors
            .retain(|_, target| target.surface.is_alive() && target.resource.is_alive());
        let game = self
            .frame_timeline
            .game
            .as_ref()
            .map(|game| game.surface.clone());
        let focused = self.frame_timeline.focused_root.clone();
        for target in self.frame_timeline.cpu_floors.values_mut() {
            // A game's threads have the floors its frames demand, and input
            // that drives it never stops: interaction adds nothing.
            let floor = if focused.as_ref() == Some(&target.surface)
                && game.as_ref() != Some(&target.surface)
            {
                focused_floor
            } else {
                0
            };
            if floor != target.sent {
                target.resource.cpu_floor(floor);
                target.sent = floor;
            }
        }
    }

    /// The focused window is a game while it is fullscreen.
    fn update_game(&mut self) {
        let candidate = self
            .frame_timeline
            .focused_root
            .clone()
            .filter(|surface| surface.is_alive())
            .and_then(|surface| {
                let output = self.fullscreen_output_of(&surface)?;
                Some((surface, output))
            });
        let Some((surface, output)) = candidate else {
            self.stop_game();
            return;
        };
        let refresh = self
            .outputs
            .iter()
            .find(|entry| entry.id == output)
            .and_then(|entry| entry.output.current_mode())
            .and_then(|mode| u64::try_from(mode.refresh).ok())
            .filter(|millihertz| *millihertz > 0)
            .map(|millihertz| Duration::from_nanos(1_000_000_000_000 / millihertz));
        // The content may name its rate on a subsurface of the window, as
        // refresh_votes counts it.
        let rate = self
            .frame_timeline
            .frame_rates()
            .filter(|(timeline, rate)| *rate > 0 && root_surface(timeline) == surface)
            .map(|(_, rate)| rate)
            .max()
            .map(|rate| Duration::from_nanos(1_000_000_000_000 / u64::from(rate)));
        let Some(refresh) = refresh else {
            self.stop_game();
            return;
        };
        if let Some(game) = self
            .frame_timeline
            .game
            .as_mut()
            .filter(|game| game.surface == surface)
        {
            game.refresh = refresh;
            game.rate = rate;
            return;
        }
        self.stop_game();
        let remote = self
            .frame_timeline
            .cpu_floors
            .get(&surface.id())
            .map(|target| target.resource.clone())
            .filter(|resource| resource.is_alive() && resource.version() >= 4);
        let pid = match remote {
            Some(_) => None,
            None => match self.frame_timeline.focused_pid {
                Some(pid) => Some(pid),
                None => return,
            },
        };
        let key = self.frame_timeline.next_game;
        self.frame_timeline.next_game += 1;
        crate::cpu_scheduling::game_started(key, pid);
        if let Some(resource) = &remote {
            resource.content_threads(1);
        }
        info!(surface = ?surface.id(), key, pid, remote = remote.is_some(), "game: fullscreen window in focus");
        self.frame_timeline.game = Some(GameWindow {
            key,
            surface,
            remote,
            content: None,
            direct_subscription: None,
            counts: HashMap::default(),
            counted_since: Instant::now(),
            refresh,
            rate,
            motion_spans: 0,
            last_frame: Instant::now(),
        });
    }

    fn stop_game(&mut self) {
        let Some(game) = self.frame_timeline.game.take() else {
            return;
        };
        crate::cpu_scheduling::game_stopped(game.key);
        if let Some(resource) = game.remote.filter(|resource| resource.is_alive()) {
            resource.content_threads(0);
        }
        info!(key = game.key, "game: window left focus or fullscreen");
    }

    /// The game whose client hands over its threads through `resource`.
    fn remote_game(&self, resource: &DenialSurfaceFrameTimelineV1) -> Option<u64> {
        self.frame_timeline
            .game
            .as_ref()
            .filter(|game| game.remote.as_ref() == Some(resource))
            .map(|game| game.key)
    }

    /// `output` switches between `rates` (mHz, the user's first).
    pub(crate) fn set_output_refresh_rates(&mut self, output: OutputId, rates: Vec<u32>) {
        self.frame_timeline.set_refresh_rates(output, rates);
    }

    /// `output` now shows `millihertz`: its wl_output mode says so, and
    /// presentation feedback carries that period. `user` is the rate (mHz)
    /// the user chose, which stays listed.
    pub(crate) fn output_refresh_shown(&mut self, output: OutputId, millihertz: u32, user: u32) {
        let Some(entry) = self.outputs.iter().find(|entry| entry.id == output) else {
            return;
        };
        let Some(current) = entry.output.current_mode() else {
            return;
        };
        let Ok(refresh) = i32::try_from(millihertz) else {
            return;
        };
        if current.refresh == refresh {
            return;
        }
        let mode = smithay::output::Mode {
            size: current.size,
            refresh,
        };
        entry
            .output
            .change_current_state(Some(mode), None, None, None);
        // The preferred mode and the user's stay listed; a switched-to rate
        // goes when the output leaves it.
        if entry.output.preferred_mode() != Some(current)
            && u32::try_from(current.refresh).ok() != Some(user)
        {
            entry.output.delete_mode(current);
        }
    }

    pub(super) fn invalidate_frame_timeline(&mut self) {
        self.frame_timeline.reset();
    }

    pub(super) fn invalidate_output_frame_timeline(&mut self, output: OutputId) {
        self.frame_timeline.begin_new_epoch(output);
    }

    fn frame_timeline_output_id(&self, resource: &WlOutput) -> Option<OutputId> {
        let output = Output::from_resource(resource)?;
        self.outputs
            .iter()
            .find(|entry| entry.output == output)
            .map(|entry| entry.id)
    }

    fn register_surface_timeline(
        &mut self,
        surface: &WlSurface,
        resource: &DenialSurfaceFrameTimelineV1,
    ) -> Result<(), TargetError> {
        with_states(surface, |states| {
            states
                .data_map
                .insert_if_missing_threadsafe(|| Mutex::new(SurfaceTimelineState::default()));
            let state = states
                .data_map
                .get::<Mutex<SurfaceTimelineState>>()
                .expect("surface timeline state was just installed");
            let mut state = lock_surface_state(state);
            if state.owner.is_some() {
                return Err(TargetError::InvalidIdentity);
            }
            state.owner = Some(resource.id());
            state.pending = None;
            Ok(())
        })
    }

    fn unregister_surface_timeline(
        &mut self,
        surface: &WlSurface,
        resource: &DenialSurfaceFrameTimelineV1,
    ) {
        with_states(surface, |states| {
            let Some(state) = states.data_map.get::<Mutex<SurfaceTimelineState>>() else {
                return;
            };
            let mut state = lock_surface_state(state);
            if state.owner.as_ref() == Some(&resource.id()) {
                state.owner = None;
                state.pending = None;
            }
        });
    }

    fn set_surface_target(
        &mut self,
        surface_resource: &DenialSurfaceFrameTimelineV1,
        surface: &WlSurface,
        timeline: &DenialOutputFrameTimelineV1,
        token: FrameToken,
    ) {
        let subscription = self.frame_timeline.subscriptions.get(&timeline.id());
        let output = subscription.and_then(|subscription| subscription.output);
        let mut rejection = if token.epoch == 0
            || token.sequence == 0
            || output.and_then(|output| self.frame_timeline.current_epoch(output))
                != Some(token.epoch)
            || token.sequence > self.frame_timeline.next_sequence
        {
            Some(TargetRejection::InvalidIdentity)
        } else {
            None
        };
        if rejection.is_none() && subscription.is_none_or(|subscription| !subscription.active) {
            rejection = Some(TargetRejection::InactiveTimeline);
        }
        if rejection.is_none()
            && let (Some(grant), Some(subscription), Some(output)) =
                (self.frame_timeline.grants.get(&token), subscription, output)
            && (grant.output != output || !subscription.grants.contains(&token))
        {
            rejection = Some(TargetRejection::WrongOutput);
        }

        with_states(surface, |states| {
            let Some(state) = states.data_map.get::<Mutex<SurfaceTimelineState>>() else {
                warn!(
                    ?token,
                    "ignored target for a surface without timeline state"
                );
                return;
            };
            let mut state = lock_surface_state(state);
            if state.owner.as_ref() != Some(&surface_resource.id()) {
                warn!(
                    ?token,
                    "ignored target from a stale surface timeline object"
                );
                return;
            }
            if state
                .last_consumed
                .is_some_and(|previous| !newer(token, previous))
                || state.pending.as_ref().is_some_and(|pending| {
                    pending.rejection.is_none() && !newer(token, pending.token)
                })
            {
                rejection = Some(TargetRejection::Regression);
            }
            state.pending = Some(PendingSurfaceTarget {
                token,
                timeline: timeline.id(),
                output,
                rejection,
            });
        });
    }

    /// Consume the double-buffered target and decide whether this commit is
    /// latched for its grant. A commit that cannot be still applies, untargeted,
    /// once its buffer is ready: cancelling it would leave its state cached
    /// until the surface's next commit.
    pub(super) fn accept_frame_timeline_commit(
        &mut self,
        surface: &WlSurface,
        has_new_buffer: bool,
        on_plane: bool,
    ) -> Option<FrameTargetReservation> {
        let surface_id = surface.id();
        let state = with_states(surface, |states| {
            states
                .data_map
                .get::<Mutex<SurfaceTimelineState>>()
                .map(|state| {
                    let mut state = lock_surface_state(state);
                    if state.owner.is_none() {
                        return (false, None);
                    }
                    let pending = state.pending.take();
                    if let Some(pending) = pending.as_ref()
                        && pending.rejection.is_none()
                    {
                        state.last_consumed = Some(pending.token);
                    }
                    (true, pending)
                })
                .unwrap_or((false, None))
        });
        let (constrained, pending) = state;
        if !constrained {
            return None;
        }
        let Some(pending) = pending else {
            if has_new_buffer {
                warn!(
                    ?surface_id,
                    frame_state = "untargeted",
                    "applying an untargeted exact-timeline buffer commit"
                );
            }
            return None;
        };
        if let Some(rejection) = pending.rejection {
            debug!(
                ?surface_id,
                frame_epoch = pending.token.epoch,
                frame_sequence = pending.token.sequence,
                frame_state = rejection.name(),
                "applying a commit with a semantically invalid target untargeted"
            );
            return None;
        }
        if !has_new_buffer {
            self.frame_timeline.discarded_by_configure(pending.token);
            debug!(
                ?surface_id,
                frame_epoch = pending.token.epoch,
                frame_sequence = pending.token.sequence,
                frame_state = "discarded_by_configure",
                "surface target was consumed by a commit without a new buffer"
            );
            return None;
        }
        let manager = &mut self.frame_timeline;
        let direct_game = manager
            .game
            .as_mut()
            .filter(|game| on_plane && game.content.as_ref() == Some(&surface_id));
        let direct = direct_game.is_some();
        if let Some(game) = direct_game
            && game
                .direct_subscription
                .as_ref()
                .is_none_or(|(s, id)| s != surface || id != &pending.timeline)
        {
            game.direct_subscription = Some((surface.clone(), pending.timeline.clone()));
        }
        let eligible_grant = manager.reserve_commit(&pending, direct, Instant::now());
        debug!(
            ?surface_id,
            frame_epoch = pending.token.epoch,
            frame_sequence = pending.token.sequence,
            frame_state = if eligible_grant.is_some() {
                "accepted"
            } else {
                "missed_deadline"
            },
            "consumed exact surface target"
        );
        if eligible_grant.is_none() {
            manager.missed(pending.token);
        }
        eligible_grant
    }

    pub(super) fn frame_target_ready(&mut self, target: FrameTargetReservation, surface: ObjectId) {
        self.frame_timeline.ready(target.token);
        debug!(
            ?surface,
            frame_epoch = target.token.epoch,
            frame_sequence = target.token.sequence,
            frame_state = "ready",
            "targeted surface commit became ready before its latch"
        );
    }

    pub(super) fn frame_target_missed(
        &mut self,
        target: FrameTargetReservation,
        surface: ObjectId,
    ) {
        self.frame_timeline.missed(target.token);
        debug!(
            ?surface,
            frame_epoch = target.token.epoch,
            frame_sequence = target.token.sequence,
            frame_state = "missed_deadline",
            "targeted surface commit missed its latch"
        );
    }

    pub(super) fn frame_target_blocker(
        &self,
        target: FrameTargetReservation,
    ) -> FrameDeadlineBlocker {
        // Epochs start at one, so a detached zero guard reads as ended.
        let guard = self
            .frame_timeline
            .epochs
            .get(&target.output)
            .map(|current| Arc::clone(&current.guard))
            .unwrap_or_default();
        FrameDeadlineBlocker::new(target.deadline, guard, target.token.epoch)
    }

    pub(crate) fn direct_slot_deadline(&self) -> Option<Instant> {
        self.frame_timeline
            .open_direct
            .as_ref()
            .map(|slot| slot.until)
    }

    pub(crate) fn ready_direct_slot(&self) -> Option<(FrameTick, i64)> {
        let manager = &self.frame_timeline;
        let slot = manager.open_direct.as_ref()?;
        let grant = manager.grants.get(&slot.previous)?;
        let game = manager.game.as_ref()?;
        let (surface, id) = game.direct_subscription.as_ref()?;
        if grant.ready_commits == 0
            || game.content.as_ref() != Some(&surface.id())
            || id != &slot.subscription
            || !crate::client_release::latches_unsignaled(surface)
        {
            return None;
        }
        Some((slot.tick, self.surface_id(surface)? as i64))
    }

    pub(crate) fn close_direct_slot(&mut self, rendered: bool) -> std::io::Result<()> {
        if self
            .frame_timeline
            .close_direct_slot(rendered, Instant::now())
        {
            self.display_handle.flush_clients()?;
        }
        Ok(())
    }

    /// Grants the flip after `tick`'s. A commit that Denial composes latches
    /// at `tick`'s flip, where the next tick renders it. `direct_lead` is the
    /// output's submit lead while it shows a client's buffer on a direct
    /// plane: the game whose buffer that is gets `direct_latch` instead.
    pub(super) fn publish_frame_grant(
        &mut self,
        tick: FrameTick,
        direct_lead: Option<Duration>,
        unused: bool,
    ) -> usize {
        let latch = self.presentation.timeline_time(tick.presentation_target);
        let Some(target_instant) = tick.presentation_target.checked_add(tick.nominal_interval)
        else {
            return 0;
        };
        let target = self.presentation.timeline_time(target_instant);
        let direct = self.frame_timeline.game.as_ref().and_then(|game| {
            let (surface, subscription) = game.direct_subscription.as_ref()?;
            let lead = direct_lead?;
            (game.content.as_ref() == Some(&surface.id())
                && crate::client_release::latches_unsignaled(surface))
            .then(|| (subscription.clone(), lead))
        });
        self.frame_timeline
            .publish(tick, latch, target, direct, unused)
    }
}

const DEADLINE_PENDING: u8 = 0;
const DEADLINE_READY: u8 = 1;
const DEADLINE_MISSED: u8 = 2;

/// A transaction blocker paired with the producer acquire fence. It holds the
/// commit until the race between that fence and the named compositor latch is
/// settled, so the grant records the commit as ready or missed before it
/// applies.
///
/// It never cancels the transaction. Smithay would keep a cancelled commit's
/// state cached until the surface's next applied commit and merge it there;
/// if that commit detaches the surface, or never comes, the buffer's syncobj
/// release point is never signalled and the producer stalls. A commit that
/// misses its latch, or whose epoch ends first, applies once its acquire fence
/// allows and is shown at the next opportunity.
#[derive(Clone, Debug)]
pub(super) struct FrameDeadlineBlocker {
    state: Arc<AtomicU8>,
    deadline: Instant,
    epoch_guard: Arc<AtomicU64>,
    epoch: u64,
}

impl FrameDeadlineBlocker {
    pub(super) fn new(deadline: Instant, epoch_guard: Arc<AtomicU64>, epoch: u64) -> Self {
        Self {
            state: Arc::new(AtomicU8::new(DEADLINE_PENDING)),
            deadline,
            epoch_guard,
            epoch,
        }
    }

    /// Complete the readiness race once. `Some(true)` means ready before the
    /// latch, `Some(false)` means the fence itself arrived late, and `None`
    /// means the deadline timer already made the transition.
    pub(super) fn release_if_on_time(&self, now: Instant) -> Option<bool> {
        let terminal = if now < self.deadline && self.epoch_is_current() {
            DEADLINE_READY
        } else {
            DEADLINE_MISSED
        };
        self.state
            .compare_exchange(
                DEADLINE_PENDING,
                terminal,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .ok()
            .map(|_| terminal == DEADLINE_READY)
    }

    pub(super) fn miss_if_pending(&self) -> bool {
        self.state
            .compare_exchange(
                DEADLINE_PENDING,
                DEADLINE_MISSED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    fn epoch_is_current(&self) -> bool {
        self.epoch_guard.load(Ordering::Acquire) == self.epoch
    }
}

impl Blocker for FrameDeadlineBlocker {
    fn state(&self) -> BlockerState {
        // A grant from an ended epoch is already aborted, so its commit no
        // longer waits for the latch race.
        if self.state.load(Ordering::Acquire) == DEADLINE_PENDING && self.epoch_is_current() {
            BlockerState::Pending
        } else {
            BlockerState::Released
        }
    }
}

impl GlobalDispatch<DenialFrameTimelineManagerV1, ()> for RuntimeState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<DenialFrameTimelineManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<DenialFrameTimelineManagerV1, ()> for RuntimeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &DenialFrameTimelineManagerV1,
        request: denial_frame_timeline_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            denial_frame_timeline_manager_v1::Request::GetTimeline { id, output } => {
                let output_id = state
                    .wayland
                    .as_ref()
                    .and_then(|frontend| frontend.frame_timeline_output_id(&output));
                let resource = data_init.init(id, OutputTimelineUserData { _output: output_id });
                if let Some(frontend) = state.wayland.as_mut() {
                    frontend.frame_timeline.register(output_id, resource);
                }
            }
            denial_frame_timeline_manager_v1::Request::GetSurfaceTimeline { id, surface } => {
                let resource = data_init.init(
                    id,
                    SurfaceTimelineUserData {
                        surface: surface.clone(),
                    },
                );
                let result = state
                    .wayland
                    .as_mut()
                    .ok_or(TargetError::InvalidIdentity)
                    .and_then(|frontend| frontend.register_surface_timeline(&surface, &resource));
                if result.is_err() {
                    resource.post_error(
                        denial_surface_frame_timeline_v1::Error::InvalidIdentity,
                        "surface already has an exact frame timeline".to_owned(),
                    );
                } else if resource.version() >= 3
                    && smithay::wayland::compositor::get_parent(&surface).is_none()
                    && let Some(frontend) = state.wayland.as_mut()
                {
                    frontend.frame_timeline.cpu_floors.insert(
                        surface.id(),
                        CpuFloorTarget {
                            surface: surface.clone(),
                            resource,
                            sent: 0,
                        },
                    );
                }
            }
            denial_frame_timeline_manager_v1::Request::Destroy => {}
        }
    }
}

impl Dispatch<DenialOutputFrameTimelineV1, OutputTimelineUserData> for RuntimeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &DenialOutputFrameTimelineV1,
        request: denial_output_frame_timeline_v1::Request,
        _data: &OutputTimelineUserData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            denial_output_frame_timeline_v1::Request::SetActive { active: 0 } => {
                if let Some(frontend) = state.wayland.as_mut() {
                    frontend.frame_timeline.set_active(&resource.id(), false);
                }
            }
            denial_output_frame_timeline_v1::Request::SetActive { active: 1 } => {
                if let Some(frontend) = state.wayland.as_mut() {
                    frontend.frame_timeline.set_active(&resource.id(), true);
                }
            }
            denial_output_frame_timeline_v1::Request::SetActive { active } => resource.post_error(
                denial_output_frame_timeline_v1::Error::InvalidActive,
                format!("invalid frame timeline active value {active}"),
            ),
            denial_output_frame_timeline_v1::Request::Destroy => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &DenialOutputFrameTimelineV1,
        _data: &OutputTimelineUserData,
    ) {
        if let Some(frontend) = state.wayland.as_mut() {
            frontend.frame_timeline.unregister(&resource.id());
        }
    }
}

impl Dispatch<DenialSurfaceFrameTimelineV1, SurfaceTimelineUserData> for RuntimeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &DenialSurfaceFrameTimelineV1,
        request: denial_surface_frame_timeline_v1::Request,
        data: &SurfaceTimelineUserData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            denial_surface_frame_timeline_v1::Request::SetTarget {
                timeline,
                epoch_hi,
                epoch_lo,
                sequence_hi,
                sequence_lo,
            } => {
                if !timeline.id().same_client_as(&resource.id()) {
                    resource.post_error(
                        denial_surface_frame_timeline_v1::Error::InvalidIdentity,
                        "frame timeline belongs to another client".to_owned(),
                    );
                    return;
                }
                let token = FrameToken {
                    epoch: join_u64(epoch_hi, epoch_lo),
                    sequence: join_u64(sequence_hi, sequence_lo),
                };
                if let Some(frontend) = state.wayland.as_mut() {
                    frontend.set_surface_target(resource, &data.surface, &timeline, token);
                } else {
                    warn!(
                        ?token,
                        "ignored frame target while Wayland frontend is unavailable"
                    );
                }
            }
            denial_surface_frame_timeline_v1::Request::SetFrameRate { millihertz } => {
                if let Some(frontend) = state.wayland.as_mut() {
                    let rates = &mut frontend.frame_timeline.frame_rates;
                    if millihertz == 0 {
                        rates.remove(&data.surface.id());
                    } else {
                        rates.insert(data.surface.id(), (data.surface.clone(), millihertz));
                    }
                    debug!(surface = ?data.surface.id(), millihertz, "surface frame rate");
                }
            }
            denial_surface_frame_timeline_v1::Request::AddContentThread { tid, counter } => {
                if let Some(key) = state
                    .wayland
                    .as_ref()
                    .and_then(|frontend| frontend.remote_game(resource))
                {
                    crate::cpu_scheduling::game_thread(key, tid, Some(counter));
                }
            }
            denial_surface_frame_timeline_v1::Request::RemoveContentThread { tid } => {
                if let Some(key) = state
                    .wayland
                    .as_ref()
                    .and_then(|frontend| frontend.remote_game(resource))
                {
                    crate::cpu_scheduling::game_thread(key, tid, None);
                }
            }
            denial_surface_frame_timeline_v1::Request::Destroy => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &DenialSurfaceFrameTimelineV1,
        data: &SurfaceTimelineUserData,
    ) {
        if let Some(frontend) = state.wayland.as_mut() {
            frontend
                .frame_timeline
                .frame_rates
                .remove(&data.surface.id());
            frontend
                .frame_timeline
                .cpu_floors
                .retain(|_, target| target.resource != *resource);
            if frontend
                .frame_timeline
                .game
                .as_ref()
                .is_some_and(|game| game.remote.as_ref() == Some(resource))
            {
                frontend.stop_game();
            }
            frontend.unregister_surface_timeline(&data.surface, resource);
        }
    }
}

fn send_refresh_rates(resource: &DenialOutputFrameTimelineV1, rates: &[u32]) {
    if resource.version() >= 2 {
        resource.refresh_rates(rates.iter().flat_map(|rate| rate.to_ne_bytes()).collect());
    }
}

/// The window surface `surface` belongs to.
fn root_surface(surface: &WlSurface) -> WlSurface {
    let mut root = surface.clone();
    while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
        root = parent;
    }
    root
}

const fn join_u64(high: u32, low: u32) -> u64 {
    (high as u64) << 32 | low as u64
}

const fn split_u64(value: u64) -> (u32, u32) {
    ((value >> 32) as u32, value as u32)
}

/// Sequences are allocated once across all outputs, so they alone order two
/// identities, whichever outputs and epochs issued them.
fn newer(token: FrameToken, previous: FrameToken) -> bool {
    token.sequence > previous.sequence
}

fn cadence_changed(previous: OutputCadence, tick: FrameTick) -> bool {
    tick.sequence <= previous.sequence || tick.nominal_interval != previous.nominal_interval
}

fn duration_nanos(value: Duration) -> u64 {
    u64::try_from(value.as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::wayland_server::Display;

    #[test]
    fn motion_is_frames_every_span_in_a_row() {
        let second = Duration::from_secs(1);
        // A 24 fps film and a 60 fps game move; a clock ticking once a
        // second and a terminal do not.
        assert_eq!(motion_spans(0, 24, second), 1);
        assert_eq!(motion_spans(2, 60, second), 3);
        assert_eq!(motion_spans(5, 1, second), 0);
        // A span counted late is judged by its rate.
        assert_eq!(motion_spans(1, 15, Duration::from_millis(1_500)), 2);
        assert_eq!(motion_spans(1, 12, Duration::from_millis(1_500)), 0);
    }
    use smithay::reexports::wayland_server::backend::ClientData;
    use std::io::{ErrorKind, Read};
    use std::os::unix::net::UnixStream;

    const GRANT: u32 = 0;
    const EPOCH: u32 = 1;
    const PERIOD: Duration = Duration::from_micros(8_333);

    struct TestClient;
    impl ClientData for TestClient {}

    /// One client connection with real timeline objects; no compositor
    /// session, output or surface.
    struct Fixture {
        display: Display<RuntimeState>,
        manager: FrameTimelineManager,
        client: Client,
        socket: UnixStream,
    }

    impl Fixture {
        fn new() -> Self {
            let display = Display::<RuntimeState>::new().unwrap();
            let mut handle = display.handle();
            let manager = FrameTimelineManager::new(&handle);
            let (socket, server) = UnixStream::pair().unwrap();
            socket.set_nonblocking(true).unwrap();
            let client = handle.insert_client(server, Arc::new(TestClient)).unwrap();
            Self {
                display,
                manager,
                client,
                socket,
            }
        }

        fn subscribe(&mut self, output: u64) -> ObjectId {
            let output = Some(OutputId(output));
            let resource = self
                .client
                .create_resource::<DenialOutputFrameTimelineV1, _, RuntimeState>(
                    &self.display.handle(),
                    1,
                    OutputTimelineUserData { _output: output },
                )
                .unwrap();
            let id = resource.id();
            self.manager.register(output, resource);
            self.manager.set_active(&id, true);
            id
        }

        fn tick(&mut self, output: u64, sequence: u64, period: Duration) -> FrameToken {
            let now = Instant::now();
            let output = OutputId(output);
            self.manager.publish(
                FrameTick {
                    output,
                    sequence,
                    nominal_interval: period,
                    effective_interval: period,
                    interval: period,
                    render_deadline: now,
                    presentation_target: now + period,
                },
                Duration::from_secs(1),
                Duration::from_secs(2),
                None,
                false,
            );
            self.manager
                .grants
                .iter()
                .filter(|(_, record)| record.output == output)
                .map(|(token, _)| *token)
                .max_by_key(|token| token.sequence)
                .unwrap()
        }

        fn guard(&self, output: u64) -> Arc<AtomicU64> {
            Arc::clone(&self.manager.epochs[&OutputId(output)].guard)
        }

        fn holds(&self, subscription: &ObjectId, token: FrameToken) -> bool {
            self.manager.subscriptions[subscription]
                .grants
                .contains(&token)
        }

        /// (object, opcode) of every event sent since the last call.
        fn events(&mut self) -> Vec<(u32, u32)> {
            self.packets()
                .into_iter()
                .map(|(id, op, _)| (id, op))
                .collect()
        }

        fn packets(&mut self) -> Vec<(u32, u32, Vec<u32>)> {
            read_packets(&mut self.display, &mut self.socket)
        }

        /// A subscription of another client, and that client's connection.
        fn subscribe_foreign(&mut self, output: u64) -> (ObjectId, UnixStream) {
            let (socket, server) = UnixStream::pair().unwrap();
            socket.set_nonblocking(true).unwrap();
            let client = self
                .display
                .handle()
                .insert_client(server, Arc::new(TestClient))
                .unwrap();
            let own = std::mem::replace(&mut self.client, client);
            let id = self.subscribe(output);
            self.client = own;
            (id, socket)
        }
    }

    /// (object, opcode, arguments) of every event `socket`'s client was sent
    /// since the last call.
    fn read_packets(
        display: &mut Display<RuntimeState>,
        socket: &mut UnixStream,
    ) -> Vec<(u32, u32, Vec<u32>)> {
        display.flush_clients().unwrap();
        let mut bytes = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            match socket.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => bytes.extend_from_slice(&buffer[..count]),
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => panic!("reading protocol events: {error}"),
            }
        }
        let words = bytes
            .chunks_exact(4)
            .map(|word| u32::from_ne_bytes(word.try_into().unwrap()))
            .collect::<Vec<_>>();
        let mut events = Vec::new();
        let mut offset = 0;
        while offset < words.len() {
            let length = (words[offset + 1] >> 16) as usize / 4;
            events.push((
                words[offset],
                words[offset + 1] & 0xffff,
                words[offset + 2..offset + length].to_vec(),
            ));
            offset += length;
        }
        events
    }

    const LEAD: Duration = Duration::from_millis(2);

    /// Ticks one period apart from `base`, and their grants' regular times.
    fn direct_tick(base: Instant, sequence: u32) -> FrameTick {
        FrameTick {
            output: OutputId(1),
            sequence: u64::from(sequence),
            render_deadline: base + PERIOD * sequence,
            presentation_target: base + PERIOD * (sequence + 1),
            nominal_interval: PERIOD,
            effective_interval: PERIOD,
            interval: PERIOD,
        }
    }

    fn publish_direct(
        fixture: &mut Fixture,
        base: Instant,
        sequence: u32,
        direct: Option<&ObjectId>,
        unused: bool,
    ) {
        fixture.manager.publish(
            direct_tick(base, sequence),
            PERIOD * (sequence + 1),
            PERIOD * (sequence + 2),
            direct.map(|id| (id.clone(), LEAD)),
            unused,
        );
    }

    /// latch_nsec and target_nsec of the grant `id` received (all in second
    /// zero).
    fn grant_times(packets: &[(u32, u32, Vec<u32>)], id: &ObjectId) -> (u32, u32) {
        let (_, _, words) = packets
            .iter()
            .find(|(object, op, _)| *object == id.protocol_id() && *op == GRANT)
            .expect("the subscription received a grant");
        (words[6], words[9])
    }

    #[test]
    fn a_direct_buffer_latches_the_submit_lead_before_its_flip() {
        let mut fixture = Fixture::new();
        let game = fixture.subscribe(1);
        let clock = fixture.subscribe(1);
        let (foreign, mut foreign_socket) = fixture.subscribe_foreign(1);
        let base = Instant::now();
        publish_direct(&mut fixture, base, 1, Some(&game), false);

        let flip = (PERIOD * 3).subsec_nanos();
        let direct = (PERIOD * 3 - LEAD).subsec_nanos();
        let tick = (PERIOD * 2).subsec_nanos();
        let packets = fixture.packets();
        // The client whose buffer is on the plane is told that buffer's
        // latch on each of its timelines of the output.
        assert_eq!(grant_times(&packets, &game), (direct, flip));
        assert_eq!(grant_times(&packets, &clock), (direct, flip));
        // Another client's buffer is composed: it latches at the tick.
        let packets = read_packets(&mut fixture.display, &mut foreign_socket);
        assert_eq!(grant_times(&packets, &foreign), (tick, flip));

        let record = fixture.manager.grants.values().next().unwrap();
        assert_eq!(record.latch_deadline, base + PERIOD * 2);
        assert_eq!(
            record.direct,
            Some((game.clone(), base + PERIOD * 3 - LEAD))
        );
    }

    #[test]
    fn only_the_direct_subscriber_can_fill_an_unused_slot_before_its_successor() {
        let mut fixture = Fixture::new();
        let game = fixture.subscribe(1);
        let clock = fixture.subscribe(1);
        let base = Instant::now();
        let output = OutputId(1);
        let tick = |sequence| direct_tick(base, sequence);
        let publish = |f: &mut Fixture, sequence, unused| {
            publish_direct(f, base, sequence, Some(&game), unused)
        };
        publish(&mut fixture, 1, false);
        publish(&mut fixture, 2, true);
        let slot = fixture.manager.open_direct.as_ref().unwrap();
        let previous = slot.previous;
        let successor = slot.successor.token;
        let cutoff = slot.until;
        // The slot's buffer flips at this tick's target.
        assert_eq!(cutoff, tick(2).presentation_target - LEAD);
        let pending = PendingSurfaceTarget {
            token: previous,
            timeline: game.clone(),
            output: Some(output),
            rejection: None,
        };
        let arrival = tick(2).render_deadline + PERIOD / 2;
        assert!(fixture.holds(&clock, successor));
        assert!(!fixture.holds(&game, successor));
        assert!(
            fixture
                .manager
                .reserve_commit(&pending, false, arrival)
                .is_none()
        );
        assert_eq!(
            fixture
                .manager
                .reserve_commit(&pending, true, arrival)
                .unwrap()
                .deadline,
            cutoff
        );
        assert!(
            fixture
                .manager
                .reserve_commit(&pending, true, cutoff)
                .is_none()
        );
        fixture.manager.ready(previous);
        assert!(fixture.manager.close_direct_slot(true, arrival));
        assert!(!fixture.manager.close_direct_slot(true, arrival));
        assert!(fixture.holds(&game, successor));
        assert!(
            fixture
                .manager
                .reserve_commit(&pending, true, arrival)
                .is_none()
        );
        fixture.manager.presented(output, tick(2).sequence);
        assert!(!fixture.manager.grants.contains_key(&previous));

        // No client arrival releases the successor at the cutoff as well.
        publish(&mut fixture, 3, true);
        let slot = fixture.manager.open_direct.as_ref().unwrap();
        let (next, cutoff) = (slot.successor.token, slot.until);
        fixture.packets();
        assert!(fixture.manager.close_direct_slot(false, cutoff));
        assert!(!fixture.holds(&game, successor));
        assert!(fixture.holds(&game, next));
        // It is handed out a period before its own latch.
        let (latch, target) = grant_times(&fixture.packets(), &game);
        assert_eq!(latch, (PERIOD * 5 - LEAD).subsec_nanos());
        assert_eq!(target, (PERIOD * 5).subsec_nanos());
        assert_eq!(
            fixture.manager.grants[&next].direct,
            Some((game.clone(), cutoff + PERIOD))
        );

        // A normal render already used this generation.
        publish(&mut fixture, 4, false);
        assert!(fixture.manager.open_direct.is_none());
        assert!(!fixture.holds(&game, next));
    }

    #[test]
    fn a_grant_whose_latch_passed_is_not_handed_out() {
        let mut fixture = Fixture::new();
        let game = fixture.subscribe(1);
        let base = Instant::now();
        publish_direct(&mut fixture, base, 1, Some(&game), false);
        publish_direct(&mut fixture, base, 2, Some(&game), true);
        let slot = fixture.manager.open_direct.as_ref().unwrap();
        let (previous, successor) = (slot.previous, slot.successor.token);
        fixture.packets();

        // The slot is closed only after its successor's latch, as after a
        // stalled wake.
        let late = direct_tick(base, 3).presentation_target - LEAD;
        assert!(!fixture.manager.close_direct_slot(false, late));
        assert!(!fixture.manager.grants.contains_key(&previous));
        assert!(!fixture.holds(&game, successor));
        assert!(fixture.packets().is_empty());
    }

    #[test]
    fn a_direct_grant_ends_at_its_tick_once_the_output_composes() {
        let mut fixture = Fixture::new();
        let game = fixture.subscribe(1);
        let base = Instant::now();
        let output = OutputId(1);
        publish_direct(&mut fixture, base, 1, Some(&game), false);
        let direct = *fixture.manager.grants.keys().next().unwrap();
        let pending = PendingSurfaceTarget {
            token: direct,
            timeline: game.clone(),
            output: Some(output),
            rejection: None,
        };
        // Before its tick the grant takes a commit as any other does.
        let early = direct_tick(base, 1).render_deadline + PERIOD / 2;
        assert!(
            fixture
                .manager
                .reserve_commit(&pending, true, early)
                .is_some()
        );
        fixture.packets();

        // The plane was refused: the tick renders nothing, yet no slot opens.
        publish_direct(&mut fixture, base, 2, None, true);
        assert!(fixture.manager.open_direct.is_none());
        assert!(!fixture.manager.grants.contains_key(&direct));
        // A commit after the tick misses the grant and applies untargeted,
        // for the next tick to compose.
        let late = direct_tick(base, 2).render_deadline + PERIOD / 2;
        assert!(
            fixture
                .manager
                .reserve_commit(&pending, true, late)
                .is_none()
        );
        // The next grant latches at the tick again, and is handed out at once.
        let (latch, target) = grant_times(&fixture.packets(), &game);
        assert_eq!(latch, (PERIOD * 3).subsec_nanos());
        assert_eq!(target, (PERIOD * 4).subsec_nanos());
    }

    #[test]
    fn disarm_keeps_grants_other_subscriptions_hold() {
        let mut fixture = Fixture::new();
        let first = fixture.subscribe(1);
        let second = fixture.subscribe(1);
        let other_output = fixture.subscribe(2);
        let shared = fixture.tick(1, 10, PERIOD);
        let other = fixture.tick(2, 20, PERIOD);
        fixture.events();

        fixture.manager.set_active(&first, false);
        assert!(fixture.manager.grants.contains_key(&shared));
        assert!(fixture.holds(&second, shared));
        assert!(fixture.holds(&other_output, other));
        assert!(fixture.events().is_empty(), "no epoch ended");

        fixture.manager.set_active(&second, false);
        assert!(!fixture.manager.grants.contains_key(&shared));
        assert!(fixture.manager.grants.contains_key(&other));

        // Re-arming announces the unchanged epoch and replays nothing.
        fixture.manager.set_active(&first, true);
        assert_eq!(fixture.events(), [(first.protocol_id(), EPOCH)]);
        assert_eq!(
            fixture.manager.subscriptions[&first].announced_epoch,
            Some(shared.epoch)
        );
        assert!(fixture.manager.subscriptions[&first].grants.is_empty());
    }

    #[test]
    fn retiming_one_output_keeps_other_outputs_grants() {
        let mut fixture = Fixture::new();
        let retimed = fixture.subscribe(1);
        let steady = fixture.subscribe(2);
        let aborted = fixture.tick(1, 10, PERIOD);
        let kept = fixture.tick(2, 20, PERIOD);
        let deadline = Instant::now() + Duration::from_secs(1);
        let aborted_blocker = FrameDeadlineBlocker::new(deadline, fixture.guard(1), aborted.epoch);
        let kept_blocker = FrameDeadlineBlocker::new(deadline, fixture.guard(2), kept.epoch);
        fixture.events();

        let next = fixture.tick(1, 11, Duration::from_micros(16_666));
        assert_ne!(next.epoch, aborted.epoch);
        assert!(!fixture.manager.grants.contains_key(&aborted));
        assert!(fixture.holds(&steady, kept));
        assert_eq!(aborted_blocker.state(), BlockerState::Released);
        assert_eq!(kept_blocker.state(), BlockerState::Pending);
        assert_eq!(
            fixture.events(),
            [
                (retimed.protocol_id(), EPOCH),
                (retimed.protocol_id(), GRANT)
            ]
        );

        // The older epoch on output 2 still orders after output 1's grant.
        let later = fixture.tick(2, 21, PERIOD);
        assert!(later.epoch < next.epoch);
        assert!(newer(later, next));
    }

    #[test]
    fn disarm_keeps_a_latched_grant_until_presentation() {
        let mut fixture = Fixture::new();
        let subscription = fixture.subscribe(1);
        let latched = fixture.tick(1, 10, PERIOD);
        fixture.manager.ready(latched);
        let pending = fixture.tick(1, 11, PERIOD);

        fixture.manager.set_active(&subscription, false);
        assert!(fixture.manager.grants.contains_key(&latched));
        assert!(!fixture.manager.grants.contains_key(&pending));

        fixture.manager.presented(OutputId(1), 11);
        assert!(fixture.manager.grants.is_empty());
    }

    #[test]
    fn output_reset_spares_other_outputs() {
        let mut fixture = Fixture::new();
        fixture.subscribe(1);
        let steady = fixture.subscribe(2);
        let aborted = fixture.tick(1, 10, PERIOD);
        let kept = fixture.tick(2, 20, PERIOD);
        fixture.events();

        fixture.manager.begin_new_epoch(OutputId(1));
        assert!(!fixture.manager.grants.contains_key(&aborted));
        assert!(fixture.holds(&steady, kept));

        fixture.manager.reset();
        assert!(fixture.manager.grants.is_empty());
        assert!(fixture.events().contains(&(steady.protocol_id(), EPOCH)));
    }

    #[test]
    fn acquire_before_deadline_settles_target_once() {
        let now = Instant::now();
        let guard = Arc::new(AtomicU64::new(7));
        let blocker = FrameDeadlineBlocker::new(now + Duration::from_secs(1), guard, 7);

        assert_eq!(blocker.state(), BlockerState::Pending);
        assert_eq!(blocker.release_if_on_time(now), Some(true));
        assert_eq!(blocker.state(), BlockerState::Released);
        assert!(!blocker.miss_if_pending());
        assert_eq!(blocker.release_if_on_time(now), None);
    }

    #[test]
    fn acquire_at_or_after_deadline_misses_target() {
        let now = Instant::now();
        for acquired_at in [now, now + Duration::from_nanos(1)] {
            let blocker = FrameDeadlineBlocker::new(now, Arc::new(AtomicU64::new(7)), 7);
            assert_eq!(blocker.release_if_on_time(acquired_at), Some(false));
            assert_eq!(blocker.state(), BlockerState::Released);
            assert!(!blocker.miss_if_pending());
        }
    }

    #[test]
    fn deadline_wins_if_dispatched_before_acquire() {
        let now = Instant::now();
        let blocker =
            FrameDeadlineBlocker::new(now + Duration::from_secs(1), Arc::new(AtomicU64::new(7)), 7);

        assert!(blocker.miss_if_pending());
        assert_eq!(blocker.state(), BlockerState::Released);
        assert_eq!(blocker.release_if_on_time(now), None);
    }

    #[test]
    fn invalidated_epoch_releases_without_readiness() {
        let now = Instant::now();
        let guard = Arc::new(AtomicU64::new(7));
        let blocker =
            FrameDeadlineBlocker::new(now + Duration::from_secs(1), Arc::clone(&guard), 7);
        guard.store(8, Ordering::Release);

        assert_eq!(blocker.state(), BlockerState::Released);
        assert_eq!(blocker.release_if_on_time(now), Some(false));
        assert!(!blocker.miss_if_pending());
    }

    #[test]
    fn identity_conversion_preserves_all_bits() {
        let value = 0xfedc_ba98_7654_3210;
        let (high, low) = split_u64(value);
        assert_eq!(join_u64(high, low), value);
    }

    #[test]
    fn phase_adjustment_does_not_advance_epoch() {
        let now = Instant::now();
        let nominal = Duration::from_micros(8_333);
        let previous = OutputCadence {
            sequence: 41,
            nominal_interval: nominal,
        };
        let phase_adjusted_tick = FrameTick {
            output: OutputId(7),
            sequence: 42,
            nominal_interval: nominal,
            effective_interval: nominal,
            interval: nominal + Duration::from_micros(100),
            render_deadline: now,
            presentation_target: now + nominal + Duration::from_micros(100),
        };

        assert!(!cadence_changed(previous, phase_adjusted_tick));
        assert!(cadence_changed(
            previous,
            FrameTick {
                nominal_interval: Duration::from_micros(16_666),
                ..phase_adjusted_tick
            }
        ));
    }
}
