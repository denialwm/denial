use std::error::Error;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use denial_core::topology::{OutputId, OutputTransform, PixelRect, PixelSize, RenderViewId};
use denial_core::volition::{self, CommitId, PlaneCommit, PlaneProperties, Submission, Volition};
use smithay::backend::drm::{DrmDevice, DrmError};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::reexports::calloop::ping::Ping;
use tracing::{debug, info, warn};

use super::flutter_runtime::{
    DirectBypassBaseline, DirectBypassCandidate, FlutterRuntime, ReadyOutputFrame,
};
use super::frame_scheduler::{CaptureCursorDemand, FrameCursor, FrameTick, OutputFrameRequest};
use super::kms_render::output_plane_state;
use super::kms_state::{OutputSwapchains, Scanout, ScanoutAllocator, is_amdgpu};
use super::orientation_sensor::OutputFrames;
use super::{
    DPMS_WAKE_TOPOLOGY_GRACE, PresentedOutput, RuntimeState, cpu_scheduling, render_audit_enabled,
};

#[path = "output_scheduler/delivery_trace.rs"]
mod delivery_trace;
#[path = "output_scheduler/hardware_cursor.rs"]
mod hardware_cursor;
#[path = "output_scheduler/plane_probe.rs"]
mod plane_probe;
#[path = "output_scheduler/refresh_switch.rs"]
mod refresh_switch;
use delivery_trace::{DeliveryFrame, DeliveryTrace, Outcome as DeliveryOutcome};
use denial_stagecraft::plane_candidates;
pub(crate) use hardware_cursor::CursorSprite;
use hardware_cursor::HardwareCursor;
use plane_probe::PlaneProbe;
use refresh_switch::RefreshSwitch;
pub(super) use refresh_switch::millihertz;
use smithay::reexports::drm::control::Mode;

const OUTPUT_SCHEDULER_AUDIT_INTERVAL: Duration = Duration::from_secs(1);
/// A nonblocking atomic commit should retire on the next display edge.  Give
/// slow modesets and scheduler jitter ample room, but never retain a wedged
/// KMS/GPU generation indefinitely.
const PRESENTATION_STALL_TIMEOUT: Duration = Duration::from_secs(2);
const DPMS_WAKE_RETRY_INTERVAL: Duration = Duration::from_millis(16);
// Rejected wake modesets are safe to retry while a DPMS-owned connector is
// retraining. Do not force KMS recovery before the topology debounce has had
// its chance to observe the same connector return. Accepted commits which do
// not flip still use the independent presentation watchdog below.
const DPMS_WAKE_RECOVERY_TIMEOUT: Duration = DPMS_WAKE_TOPOLOGY_GRACE;
/// Synthetic and kernel monotonic clocks can retain a small phase error.  A
/// ready target this close to the edge which just completed is nevertheless
/// unreachable: atomic state can only be latched for a later edge now.
const ELAPSED_READY_TARGET_TOLERANCE: Duration = Duration::from_millis(1);
static NEXT_READY_FENCE_TOKEN: AtomicU64 = AtomicU64::new(1);

fn kms_submit_lead(blanking: Duration, nominal_interval: Duration) -> Duration {
    // A progressive DRM timestamp can name the end of blanking, while the
    // driver's atomic latch closes earlier. Reserve 1 ms before the earliest
    // mode-bounded blanking edge for the nonblocking atomic ioctl (composed
    // frames with IN_FENCE_FD let the kernel wait on the GPU up to hardware
    // latch). Never approach the preceding opportunity, including on very high
    // refresh outputs.
    Duration::from_millis(1)
        .saturating_add(blanking)
        .min(nominal_interval / 2)
}

/// A flip that switches the refresh rate (`MODE_ID`) goes to KMS half a
/// period ahead. A video-mode DSI panel retimes only while it scans the
/// active lines, which on some end about 2 ms before the edge (#390): sent
/// at the usual lead, the switch would slip a refresh. Half a period is
/// still after the edge before, so the frame cannot land early.
fn switch_submit_lead(nominal_interval: Duration) -> Duration {
    nominal_interval / 2
}

/// Minimum overshoot past one refresh period before treating a GPU-ready
/// fixed-refresh commit as having missed the panel's hardware latch window.
const ADAPTIVE_LATCH_MISS_MARGIN: Duration = Duration::from_micros(250);
/// Maximum shortfall below the configured submit lead for a miss to count as a
/// driver latch-window miss rather than a phase-snap or scheduler-jitter delay.
const ADAPTIVE_LATCH_LEAD_TOLERANCE: Duration = Duration::from_micros(300);
/// Safety cushion added beyond the missed submit lead when widening a
/// fixed-refresh output's KMS submit lead.
const ADAPTIVE_LATCH_STEP_MARGIN: Duration = Duration::from_micros(750);
/// Miss score increment per latch-window miss and threshold to widen. Two
/// consecutive misses widen immediately; rare single hiccups decay back to
/// zero on two clean hits.
const ADAPTIVE_LATCH_MISS_WEIGHT: u8 = 2;
const ADAPTIVE_LATCH_WIDEN_THRESHOLD: u8 = 4;
/// Consecutive on-time presentations before stepping `extra` down toward zero
/// so transient startup or post-idle misses do not inflate `submit_lead` for
/// the entire session.
const ADAPTIVE_LATCH_DECAY_STREAK: u32 = 120;
const ADAPTIVE_LATCH_DECAY_STEP: Duration = Duration::from_micros(250);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct AdaptiveSubmitLead {
    extra: Duration,
    miss_score: u8,
    max_missed_lead: Duration,
    clean_streak: u32,
}

impl AdaptiveSubmitLead {
    fn reset(&mut self) {
        self.extra = Duration::ZERO;
        self.miss_score = 0;
        self.max_missed_lead = Duration::ZERO;
        self.clean_streak = 0;
    }

    fn effective(&self, blanking: Duration, period: Duration) -> Duration {
        kms_submit_lead(blanking, period)
            .saturating_add(self.extra)
            .min(period / 2)
    }

    fn observe(
        &mut self,
        submit_to_pres: Duration,
        period: Duration,
        base_lead: Duration,
        used_lead: Duration,
    ) -> Option<Duration> {
        let max_lead = period / 2;
        if submit_to_pres <= period {
            self.miss_score = self.miss_score.saturating_sub(1);
            if self.miss_score == 0 {
                self.max_missed_lead = Duration::ZERO;
            }
            if self.extra > Duration::ZERO {
                self.clean_streak = self.clean_streak.saturating_add(1);
                if self.clean_streak >= ADAPTIVE_LATCH_DECAY_STREAK {
                    self.clean_streak = 0;
                    self.extra = self.extra.saturating_sub(ADAPTIVE_LATCH_DECAY_STEP);
                }
            }
            return None;
        }
        self.clean_streak = 0;
        let missed_lead = submit_to_pres - period;
        if missed_lead <= ADAPTIVE_LATCH_MISS_MARGIN || missed_lead > max_lead {
            return None;
        }
        // Ignore misses where the commit entered KMS noticeably later than its
        // planned lead (e.g. phase snap or host scheduling jitter).
        if missed_lead.saturating_add(ADAPTIVE_LATCH_LEAD_TOLERANCE) < used_lead {
            return None;
        }
        self.max_missed_lead = self.max_missed_lead.max(missed_lead).max(used_lead);
        self.miss_score = self.miss_score.saturating_add(ADAPTIVE_LATCH_MISS_WEIGHT);
        if self.miss_score < ADAPTIVE_LATCH_WIDEN_THRESHOLD {
            return None;
        }
        let target_lead = self
            .max_missed_lead
            .saturating_add(ADAPTIVE_LATCH_STEP_MARGIN)
            .min(max_lead);
        let new_extra = target_lead.saturating_sub(base_lead);
        self.miss_score = 0;
        self.max_missed_lead = Duration::ZERO;
        if new_extra > self.extra {
            self.extra = new_extra;
            Some(base_lead.saturating_add(self.extra).min(max_lead))
        } else {
            None
        }
    }
}

/// Advances an already-elapsed fixed-refresh submission target to the next
/// physical vblank edge after `last_presented_edge`.
///
/// When a stream falls one frame behind (e.g. after a single missed edge under
/// `DENIAL_RENDER_AHEAD=1`), submitting immediately after `last_presented_edge`
/// (`+0.1..0.5 ms`) hits driver/workqueue contention on panels such as
/// `mediatek-drm` and cascades into repeated 2-vblank misses and pool stalls.
/// Anchoring elapsed targets directly to `last_presented_edge + k * step`
/// (using the learned physical period rather than a single phase-kicked tick
/// span) keeps every flip in the driver's clean pre-vblank latch window
/// without compounding phase drift or adding extra vblanks.
fn next_achievable_submit_target(
    presentation_target: Instant,
    last_presented_edge: Option<Instant>,
    effective_interval: Duration,
    now: Instant,
) -> Instant {
    let Some(last_edge) = last_presented_edge else {
        return presentation_target;
    };
    let step = effective_interval.max(Duration::from_millis(1));
    let earliest_next_edge = last_edge + step / 2;
    if presentation_target >= earliest_next_edge {
        return presentation_target;
    }
    let elapsed_periods = now.saturating_duration_since(last_edge).as_nanos() / step.as_nanos();
    let next_periods = elapsed_periods + 1;
    let step_ns = step.as_nanos().saturating_mul(next_periods);
    last_edge + Duration::from_nanos(u64::try_from(step_ns).unwrap_or(u64::MAX))
}

/// Minimum idle gap (in refresh periods since the last presentation) before a
/// fixed-refresh output treats the next frame as waking from idle and submits
/// immediately to KMS instead of waiting for a stale pre-idle vblank phase.
///
/// PSR and DRRS panels can shift their physical vblank phase across idle gaps
/// (and take extra time to exit PSR/DRRS), so sleeping until an extrapolated
/// pre-idle edge misses the real hardware vblank.
const WAKE_FROM_IDLE_PERIODS: u32 = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SubmitSchedule {
    submit_target: Instant,
    submit_lead: Duration,
    wake_from_idle: bool,
}

/// Resolves the KMS submission target and lead for a ready frame when no flip
/// is in flight on the output.
///
/// On fixed-refresh outputs waking from idle (no presentation for at least
/// `WAKE_FROM_IDLE_PERIODS` refresh periods, or no presentation observed yet),
/// bypasses the stale pre-idle vblank phase wait so KMS latches the very next
/// physical edge and re-anchors the output clock from its page-flip feedback.
/// Steady-state fixed-refresh streams, seamless `MODE_ID` refresh switches,
/// and VRR outputs keep their normal submission schedule.
fn resolve_submit_schedule(
    vrr: bool,
    switching: bool,
    presentation_target: Instant,
    last_presented_edge: Option<Instant>,
    effective_interval: Duration,
    submit_lead: Duration,
    now: Instant,
) -> SubmitSchedule {
    if vrr {
        return SubmitSchedule {
            submit_target: presentation_target,
            submit_lead,
            wake_from_idle: false,
        };
    }
    let step = effective_interval.max(Duration::from_millis(1));
    let wake_from_idle = !switching
        && last_presented_edge.is_none_or(|last_edge| {
            now.saturating_duration_since(last_edge) >= step.saturating_mul(WAKE_FROM_IDLE_PERIODS)
        });
    if wake_from_idle {
        SubmitSchedule {
            submit_target: now,
            submit_lead: Duration::ZERO,
            wake_from_idle: true,
        }
    } else {
        SubmitSchedule {
            submit_target: next_achievable_submit_target(
                presentation_target,
                last_presented_edge,
                effective_interval,
                now,
            ),
            submit_lead,
            wake_from_idle: false,
        }
    }
}

fn next_ready_fence_token() -> u64 {
    loop {
        let token = NEXT_READY_FENCE_TOKEN.fetch_add(1, Ordering::Relaxed);
        if token != 0 {
            return token;
        }
    }
}

#[derive(Debug)]
struct OutputFrame {
    delivery: Option<DeliveryFrame>,
    index: usize,
    /// True when this frame claimed an `OutputBufferBroker` slot and
    /// `ReadyFenceSlot`; false for zero-engine bypassed direct-scanout flips,
    /// which keep the current scanning output slot pinned untouched.
    owns_output_slot: bool,
    capture_revision: u64,
    request: OutputFrameRequest,
    published_at: Instant,
    fence_signaled_at: Option<Instant>,
    submitted_at: Instant,
    /// True when every `IN_FENCE_FD` on the commit had already signaled before
    /// the atomic ioctl entered KMS (or the commit carried none).
    in_fences_ready: bool,
    /// Submit lead requested from Volition for this commit (zero for DPMS wake
    /// modesets and immediate wake-from-idle submissions).
    used_submit_lead: Duration,
    /// True when this commit carried a seamless `MODE_ID` refresh switch.
    switched_mode: bool,
    /// True when this commit woke an idle fixed-refresh output and bypassed the
    /// stale pre-idle vblank phase wait to re-anchor on the hardware edge.
    wake_from_idle: bool,
    feedback: Vec<crate::surface_feedback::SurfaceFeedback>,
    /// A direct frame: the cover on the primary plane, the output buffer's
    /// region above it on an overlay plane.
    direct: Option<DirectHold>,
    /// Render completion fence handed to KMS via `IN_FENCE_FD` for a composed
    /// frame. Retained only so a rejected commit can wait before releasing the
    /// output buffer back to Flutter.
    render_fence: Option<Arc<OwnedFd>>,
}

/// A direct frame's client buffer and its framebuffer. Held while the frame
/// is on its way and on screen, so the client gets the buffer back only once
/// the flip replacing it completes.
struct DirectHold {
    direct: denial_stagecraft::plane_candidates::Direct,
    framebuffer: Option<Arc<crate::kms_state::ScanoutFramebuffer>>,
    /// The primary plane's colour properties for a YCbCr cover.
    colour: Vec<(smithay::reexports::drm::control::property::Handle, u64)>,
    /// True once a wake-only fence watch was armed for an unsignaled client
    /// acquire fence on a primary plane lacking `IN_FENCE_FD`.
    acquire_watched: bool,
}

impl DirectHold {
    /// What the frame's commit sets: the client's buffer on the primary
    /// plane, its pixels shown and its colour conversion, and the output
    /// buffer's region above it on the overlay, or the overlay as it is.
    fn commit(&self) -> DirectCommit<'_> {
        let fixed = |value: f32| (f64::from(value) * 65536.0).round() as u64;
        let [l, t, r, b] = self.direct.buffer.source;
        let [x0, y0, x1, y1] = self.direct.buffer.target;
        DirectCommit {
            client: self
                .framebuffer
                .as_ref()
                .expect("a direct frame's framebuffer is made before its commit")
                .handle(),
            source: [fixed(l), fixed(t), fixed(r - l), fixed(b - t)],
            crtc: [
                i64::from(x0) as u64,
                i64::from(y0) as u64,
                (x1 - x0) as u64,
                (y1 - y0) as u64,
            ],
            colour: &self.colour,
            overlays: if self.direct.kept {
                [None; 2]
            } else {
                self.direct.overlay_rects()
            },
            transparent: self.direct.transparent,
            height: self.direct.output_height,
            kept: self.direct.kept,
            underlay_baked: self.direct.underlay_baked,
            key: self.direct.key,
            acquire: self
                .direct
                .buffer
                .guard
                .as_ref()
                .and_then(|guard| guard.pending_acquire().cloned()),
        }
    }
}

/// A direct frame's commit (`DirectHold::commit`).
struct DirectCommit<'a> {
    client: smithay::reexports::drm::control::framebuffer::Handle,
    /// SRC_X, SRC_Y, SRC_W, SRC_H in 16.16.
    source: [u64; 4],
    /// CRTC_X, CRTC_Y, CRTC_W, CRTC_H in display pixels.
    crtc: [u64; 4],
    colour: &'a [(smithay::reexports::drm::control::property::Handle, u64)],
    /// The overlay band regions to display (Stagecraft's target pixels);
    /// empty when nothing lies above or the overlay keeps its buffer.
    overlays: [Option<[i32; 4]>; 2],
    /// The overlay was drawn into the output buffer's transparent overlay
    /// buffer, not into the output buffer.
    transparent: bool,
    /// The output's height, which turns target rows into memory rows.
    height: u32,
    kept: bool,
    underlay_baked: bool,
    key: Option<u64>,
    /// The client's buffer latched before its producer finished it: the
    /// flip waits for this fence.
    acquire: Option<Arc<std::os::fd::OwnedFd>>,
}

impl std::fmt::Debug for DirectHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectHold")
            .field("direct", &self.direct)
            .field(
                "framebuffer",
                &self
                    .framebuffer
                    .as_ref()
                    .map(|framebuffer| framebuffer.handle()),
            )
            .finish()
    }
}

/// Classifies a ready successor against a physical completion edge.
///
/// Returns `None` when `ready`'s target has not elapsed yet, `Some(true)` when
/// it elapsed and can safely be dropped (`render_ahead` is off and the output
/// timeline has not yet consumed the replacement tick), and `Some(false)` when
/// it elapsed but must be kept and presented late so the next edge does not go
/// blank.
fn ready_successor_replaceable(
    render_ahead: bool,
    ready: &OutputFrame,
    presented_at: Instant,
    next_tick: impl FnOnce() -> Option<Instant>,
) -> Option<bool> {
    let tolerance = ELAPSED_READY_TARGET_TOLERANCE.min(ready.request.tick.interval / 4);
    if ready
        .request
        .tick
        .presentation_target
        .saturating_duration_since(presented_at)
        > tolerance
    {
        return None;
    }
    let replaceable = !render_ahead
        && next_tick()
            .is_some_and(|tick| tick <= ready.request.tick.presentation_target + tolerance);
    Some(replaceable)
}

/// Whether a `Scheduled` (not yet submitted to KMS) frame is carrying an
/// already-elapsed catch-up generation that can be safely superseded in-place
/// by a strictly newer, GPU-ready `ready` frame targeting the same or later
/// display edge.
#[allow(clippy::too_many_arguments)]
fn scheduled_supersedable(
    vrr: bool,
    waking: bool,
    strict_fingerprint_epoch: bool,
    scheduled: &ScheduledFrame,
    ready: &OutputFrame,
) -> bool {
    if vrr
        || waking
        || scheduled.frame.switched_mode
        || scheduled.frame.wake_from_idle
        || scheduled.frame.direct.is_some()
        || ready.direct.is_some()
        || scheduled.frame.index == ready.index
        || scheduled.frame.request.hardware_cursor() != ready.request.hardware_cursor()
        || (strict_fingerprint_epoch
            && scheduled.frame.request.fingerprint_epoch != ready.request.fingerprint_epoch)
    {
        return false;
    }
    let tolerance = ELAPSED_READY_TARGET_TOLERANCE.min(scheduled.frame.request.tick.interval / 4);
    let scheduled_target = scheduled.frame.request.tick.presentation_target;
    let ready_target = ready.request.tick.presentation_target;
    scheduled
        .submit_target
        .saturating_duration_since(scheduled_target)
        > tolerance
        && ready_target.saturating_duration_since(scheduled_target) > tolerance
}

#[derive(Debug)]
struct ScheduledFrame {
    commit: CommitId,
    scheduled_at: Instant,
    submit_target: Instant,
    frame: OutputFrame,
}

#[derive(Debug)]
enum InFlightFrame {
    Scheduled(ScheduledFrame),
    Submitted(OutputFrame),
}

impl InFlightFrame {
    fn frame(&self) -> &OutputFrame {
        match self {
            Self::Scheduled(scheduled) => &scheduled.frame,
            Self::Submitted(frame) => frame,
        }
    }

    fn frame_mut(&mut self) -> &mut OutputFrame {
        match self {
            Self::Scheduled(scheduled) => &mut scheduled.frame,
            Self::Submitted(frame) => frame,
        }
    }
}

#[derive(Debug)]
enum CompletionRetirement {
    Retired(OutputFrame),
    /// The kernel may report a fast page flip before calloop observes
    /// Volition's userspace submission acknowledgement. Keep that physical
    /// completion until the scheduled generation advances to Submitted.
    Deferred,
    Stale,
}

#[derive(Debug, Default)]
struct OutputPipelineFrames {
    ready: Option<OutputFrame>,
    in_flight: Option<InFlightFrame>,
}

impl OutputPipelineFrames {
    fn render_available(&self) -> bool {
        self.ready.is_none()
    }

    fn ready_blocks_retained_replay(&self) -> bool {
        self.ready.as_ref().is_some_and(|frame| {
            frame
                .direct
                .as_ref()
                .is_some_and(|hold| !direct_uses_retained_replay(&hold.direct))
        })
    }

    fn install_ready(&mut self, frame: OutputFrame) -> Result<(), &'static str> {
        if self.ready.is_some() {
            return Err("an output successor is already ready");
        }
        self.ready = Some(frame);
        Ok(())
    }

    fn schedule_ready(
        &mut self,
        commit: CommitId,
        queued_at: Option<Instant>,
        submit_target: Instant,
        render_fence: Option<Arc<OwnedFd>>,
        used_submit_lead: Duration,
        switched_mode: bool,
        wake_from_idle: bool,
    ) -> Result<(), &'static str> {
        if self.in_flight.is_some() {
            return Err("an output generation is already in Volition or KMS");
        }
        let mut frame = self
            .ready
            .take()
            .ok_or("an output successor is not ready")?;
        if let Some(delivery) = frame.delivery.as_mut() {
            delivery.queued_at = queued_at;
        }
        frame.render_fence = render_fence;
        frame.used_submit_lead = used_submit_lead;
        frame.switched_mode = switched_mode;
        frame.wake_from_idle = wake_from_idle;
        let scheduled_at = queued_at.unwrap_or_else(Instant::now);
        self.in_flight = Some(InFlightFrame::Scheduled(ScheduledFrame {
            commit,
            scheduled_at,
            submit_target,
            frame,
        }));
        Ok(())
    }

    fn supersede_scheduled_with_ready(
        &mut self,
        commit: CommitId,
        queued_at: Option<Instant>,
    ) -> Result<OutputFrame, &'static str> {
        let Some(InFlightFrame::Scheduled(scheduled)) = self.in_flight.as_mut() else {
            return Err("no scheduled output generation to supersede");
        };
        let mut replacement = self
            .ready
            .take()
            .ok_or("an output successor is not ready")?;
        if let Some(delivery) = replacement.delivery.as_mut() {
            delivery.queued_at = queued_at;
        }
        replacement.render_fence = None;
        replacement.used_submit_lead = scheduled.frame.used_submit_lead;
        replacement.switched_mode = scheduled.frame.switched_mode;
        replacement.wake_from_idle = scheduled.frame.wake_from_idle;
        scheduled.commit = commit;
        scheduled.scheduled_at = queued_at.unwrap_or_else(Instant::now);
        let replaced = std::mem::replace(&mut scheduled.frame, replacement);
        Ok(replaced)
    }

    fn scheduled_commit(&self) -> Option<CommitId> {
        match self.in_flight.as_ref() {
            Some(InFlightFrame::Scheduled(frame)) => Some(frame.commit),
            _ => None,
        }
    }

    fn acknowledge_submission(
        &mut self,
        commit: CommitId,
        submitted_at: Instant,
        in_fences_ready: bool,
    ) -> Result<usize, &'static str> {
        let in_flight = self.in_flight.take();
        match in_flight {
            Some(InFlightFrame::Scheduled(mut scheduled)) if scheduled.commit == commit => {
                scheduled.frame.submitted_at = submitted_at;
                scheduled.frame.in_fences_ready = in_fences_ready;
                if let Some(delivery) = scheduled.frame.delivery.as_mut() {
                    delivery.submitted_at = Some(submitted_at);
                }
                let index = scheduled.frame.index;
                self.in_flight = Some(InFlightFrame::Submitted(scheduled.frame));
                Ok(index)
            }
            other => {
                self.in_flight = other;
                Err("Volition submission does not match the scheduled output generation")
            }
        }
    }

    fn submitted(&self) -> Option<&OutputFrame> {
        match self.in_flight.as_ref() {
            Some(InFlightFrame::Submitted(frame)) => Some(frame),
            _ => None,
        }
    }

    fn in_flight_since(&self) -> Option<(&OutputFrame, Instant)> {
        match self.in_flight.as_ref() {
            Some(InFlightFrame::Scheduled(scheduled)) => {
                Some((&scheduled.frame, scheduled.scheduled_at))
            }
            Some(InFlightFrame::Submitted(frame)) => Some((frame, frame.submitted_at)),
            None => None,
        }
    }

    fn retire_completion(&mut self) -> CompletionRetirement {
        match self.in_flight.as_ref() {
            Some(InFlightFrame::Scheduled(_)) => CompletionRetirement::Deferred,
            Some(InFlightFrame::Submitted(_)) => match self.in_flight.take() {
                Some(InFlightFrame::Submitted(frame)) => CompletionRetirement::Retired(frame),
                _ => unreachable!("checked submitted output generation"),
            },
            None => CompletionRetirement::Stale,
        }
    }

    fn take_ready(&mut self) -> Option<OutputFrame> {
        self.ready.take()
    }

    /// The newest frame drawn that is not on screen yet.
    fn newest(&self) -> Option<&OutputFrame> {
        self.ready
            .as_ref()
            .or_else(|| self.in_flight.as_ref().map(InFlightFrame::frame))
    }

    fn has_work(&self) -> bool {
        self.ready.is_some() || self.in_flight.is_some()
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PresentationStall {
    pub(super) scanout_index: usize,
    pub(super) framebuffer_index: usize,
    pub(super) pending_frames: usize,
    pub(super) elapsed: Duration,
}

/// How long a commit may take to reach the screen. A modeset powers a panel
/// or trains a link first, and may hold the other outputs' flips meanwhile.
const fn presentation_stall_timeout(modeset_in_flight: bool) -> Duration {
    if modeset_in_flight {
        DPMS_WAKE_RECOVERY_TIMEOUT
    } else {
        PRESENTATION_STALL_TIMEOUT
    }
}

fn presentation_stall_age(
    submitted_at: Instant,
    now: Instant,
    timeout: Duration,
) -> Option<Duration> {
    let elapsed = now.saturating_duration_since(submitted_at);
    (elapsed >= timeout).then_some(elapsed)
}

fn presentation_watchdog_remaining(
    submitted_at: Instant,
    now: Instant,
    timeout: Duration,
) -> Duration {
    timeout.saturating_sub(now.saturating_duration_since(submitted_at))
}

#[derive(Debug, Default)]
struct ReadyFenceSlot {
    fence: Option<OwnedFd>,
    users: usize,
    token: u64,
    signaled: bool,
    watched: bool,
    discard_users_on_signal: usize,
}

#[derive(Debug)]
struct OutputReadyFences {
    output_id: OutputId,
    render_view_id: RenderViewId,
    configuration_generation: u64,
    size: PixelSize,
    slots: Vec<ReadyFenceSlot>,
}

impl ReadyFenceSlot {
    fn is_available(&self) -> bool {
        self.users == 0
            && self.fence.is_none()
            && self.token == 0
            && !self.signaled
            && !self.watched
            && self.discard_users_on_signal == 0
    }

    fn claim(
        &mut self,
        fence: Option<OwnedFd>,
        users: usize,
        token: u64,
        watched: bool,
    ) -> Result<(), &'static str> {
        if users == 0 || token == 0 || !self.is_available() {
            return Err("Flutter fence slot is already claimed or has no users");
        }
        self.signaled = fence.is_none();
        self.fence = fence;
        self.users = users;
        self.token = token;
        self.watched = watched;
        Ok(())
    }

    /// Reserves an idle slot whose GPU fence is being watched purely so the
    /// output buffer returns to Flutter asynchronously once the GPU finishes.
    fn claim_pending_discard(&mut self, token: u64) -> Result<(), &'static str> {
        if token == 0 || !self.is_available() {
            return Err("Flutter fence slot is already claimed");
        }
        self.fence = None;
        self.users = 1;
        self.token = token;
        self.signaled = false;
        self.watched = true;
        self.discard_users_on_signal = 1;
        Ok(())
    }

    fn mark_signaled(&mut self, token: u64) -> bool {
        if token == 0 || token != self.token || self.users == 0 {
            return false;
        }
        self.signaled = true;
        true
    }

    fn discard_user_when_signaled(&mut self) -> Result<(), &'static str> {
        if self.signaled || self.discard_users_on_signal >= self.users {
            return Err("Flutter fence discard does not reference a pending GPU user");
        }
        self.discard_users_on_signal += 1;
        Ok(())
    }

    fn release_user(&mut self) -> Result<(), &'static str> {
        self.users = self
            .users
            .checked_sub(1)
            .ok_or("Flutter frame has no pending fence user")?;
        if self.users == 0 {
            self.fence = None;
            self.token = 0;
            self.signaled = false;
            self.watched = false;
            self.discard_users_on_signal = 0;
        }
        Ok(())
    }
}

/// A panel the sensor turns, woken for the user, waits to light the way the
/// device is held now (`WakeOrientation`). A fingerprint or ambient wake
/// lights only part of it and does not wait.
fn waits_for_orientation(
    pipeline: &OutputPipeline,
    scanouts: &[Scanout],
    events: &RuntimeState,
) -> bool {
    pipeline.wake_frame_pending
        && crate::output_topology::orientation_sensor_output(
            &scanouts[pipeline.scanout_index].output.name,
        )
        && !events.fingerprint.exclusive_for(pipeline.output_id)
        && !events.ambient_display.refreshing(pipeline.output_id)
}

fn discard_ready_frame(
    runtime: &FlutterRuntime,
    output: OutputId,
    ready_fences: &mut [ReadyFenceSlot],
    frame: OutputFrame,
    pending_fence_watches: &mut Vec<ReadyFenceWatch>,
) -> Result<(), Box<dyn Error>> {
    if !frame.owns_output_slot {
        // Zero-engine bypassed direct frames never claimed a broker slot or
        // render fence; dropping `frame` releases its client buffer guard and
        // feedback directly on the compositor thread.
        return Ok(());
    }
    let slot = ready_fences
        .get_mut(frame.index)
        .ok_or("discarded Flutter frame exceeds the fence pool")?;
    if slot.signaled {
        runtime.release_output(output, frame.index)?;
        slot.release_user()?;
    } else {
        // The output no longer needs this generation, but Flutter must not
        // render into its storage until the GPU has finished producing it.
        slot.discard_user_when_signaled()?;
        if !slot.watched
            && let Some(fence) = slot.fence.take()
        {
            slot.watched = true;
            pending_fence_watches.push(ReadyFenceWatch {
                fence,
                signal: ReadyFenceSignal {
                    output,
                    index: frame.index,
                    token: slot.token,
                },
            });
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ReadyFenceSignal {
    output: OutputId,
    index: usize,
    token: u64,
}

#[derive(Debug)]
pub(super) struct ReadyFenceWatch {
    fence: OwnedFd,
    signal: ReadyFenceSignal,
}

impl ReadyFenceWatch {
    pub(super) fn into_parts(self) -> (OwnedFd, ReadyFenceSignal) {
        (self.fence, self.signal)
    }
}

/// Volition completions waiting for the compositor thread.
///
/// Volition accepts a commit right after the preceding display edge, while
/// its own page flip is still a full refresh away. `Submitted` only promotes
/// that frame's bookkeeping, so it is collected on the compositor's next wake
/// instead of causing one. If a page-flip completion arrives first and is
/// deferred waiting for `Submitted`, `request_submitted_wake` arms a one-shot
/// ping so the loop never parks with an unretired completion. Stalls and
/// failures always wake the loop immediately.
#[derive(Clone)]
pub(super) struct VolitionEvents {
    queue: Arc<Mutex<Vec<volition::Event>>>,
    wake: Ping,
    wake_on_submitted: Arc<AtomicBool>,
}

impl VolitionEvents {
    pub(super) fn new(wake: Ping) -> Self {
        Self {
            queue: Arc::default(),
            wake,
            wake_on_submitted: Arc::new(AtomicBool::new(false)),
        }
    }

    fn report(&self, event: volition::Event) {
        let wake = {
            let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            let is_submitted = matches!(event, volition::Event::Submitted { .. });
            queue.push(event);
            !is_submitted || self.wake_on_submitted.swap(false, Ordering::AcqRel)
        };
        if wake {
            self.wake.ping();
        }
    }

    fn request_submitted_wake(&self) {
        let should_ping = {
            let queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if !queue.is_empty() {
                self.wake_on_submitted.store(false, Ordering::Release);
                true
            } else {
                self.wake_on_submitted.store(true, Ordering::Release);
                false
            }
        };
        if should_ping {
            self.wake.ping();
        }
    }

    pub(super) fn has_pending(&self) -> bool {
        !self
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    }

    pub(super) fn drain_into(&self, events: &mut Vec<volition::Event>) {
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        events.append(&mut queue);
    }
}

fn plane_commit(scanout: &Scanout, size: PixelSize) -> Result<PlaneCommit, Box<dyn Error>> {
    let properties = scanout.plane_properties;
    Ok(PlaneCommit::new(
        scanout.surface.plane(),
        PlaneProperties {
            framebuffer: properties.framebuffer,
            source_x: properties.source_x,
            source_y: properties.source_y,
            source_width: properties.source_width,
            source_height: properties.source_height,
            crtc_x: properties.crtc_x,
            crtc_y: properties.crtc_y,
            crtc_width: properties.crtc_width,
            crtc_height: properties.crtc_height,
            rotation: scanout.rotation_property(OutputTransform::Normal)?,
            in_fence_fd: properties.in_fence_fd,
        },
        PixelRect {
            x: 0,
            y: 0,
            width: size.width,
            height: size.height,
        },
    ))
}

struct OutputPipeline {
    cursor: Option<HardwareCursor>,
    /// Direct scanout, block 2: what a plane could have shown.
    planes: PlaneProbe,
    output_id: OutputId,
    scanout_index: usize,
    scanning: usize,
    /// The frame on screen is direct: its client buffer, held.
    scanning_direct: Option<DirectHold>,
    /// Contract captured from the last direct frame published by Flutter,
    /// allowing compatible client DMA-BUFs to bypass Flutter and Stagecraft.
    direct_bypass: Option<DirectBypassBaseline>,
    /// The latch of the surface the last direct frame published showed,
    /// set while this output scans it out (`ScanoutLatch`).
    latched: Option<Arc<denial_kms::client_release::ScanoutLatch>>,
    /// What the overlay plane shows (`Direct::key`), when a frame may keep
    /// it; `scanning` is its output buffer once that frame is on screen.
    overlay_key: Option<u64>,
    /// Whether this output's claimed overlay planes support `IN_FENCE_FD`
    /// (`Scanout::overlays_take_in_fence`).
    overlay_takes_in_fence: bool,
    /// Where the frame on screen shows the cursor.
    scanning_cursor: FrameCursor,
    frames: OutputPipelineFrames,
    powering_off: bool,
    /// Set once the commit that turns the output off went to KMS.
    kms_power_off: Option<KmsPowerOff>,
    wake_modeset: Option<WakeModeset>,
    wake_frame_pending: bool,
    request: PlaneCommit,
    /// The blanking limit KMS last reported for this output's CRTC.
    blanking: Duration,
    /// Per-output adaptive extra submit lead learned from consecutive
    /// GPU-ready latch misses on fixed-refresh drivers whose latch window
    /// closes earlier than `1 ms + blanking`.
    latch_lead: AdaptiveSubmitLead,
    /// The last physical presentation edge observed from KMS for this output.
    last_presented_edge: Option<Instant>,
    /// Variable refresh: the panel waits for each frame, so there is no
    /// fixed edge for a late frame to miss.
    vrr: bool,
    /// Minimum refresh rate (Hz) used to keep an idle variable refresh output
    /// in range across seamless refresh switches; `None` when VRR is off or
    /// KMS permanently refused idle repeats.
    vrr_min_hz: Option<u32>,
    /// On a variable refresh output, how long the panel may go without a new
    /// frame before Denial shows the current one again (`refresh_idle_vrr`).
    vrr_hold: Option<Duration>,
    /// Backoff deadline after a transient EBUSY/EAGAIN/EINTR on an idle VRR repeat.
    vrr_retry_at: Option<Instant>,
    /// When KMS last showed a frame here: a presented frame or an idle refresh.
    last_scanout_at: Instant,
    /// A gamma LUT the next flips carry (`CrtcLut`).
    crtc_lut: CrtcLut,
}

/// A gamma LUT that changes with the flips instead of in a blocking ioctl of
/// its own: night light's fade steps. Each flip carries the newest LUT until
/// one that carries it reaches the screen. Never with a refresh switch: msm
/// takes a color change with a new mode as a modeset.
#[derive(Debug, Default)]
struct CrtcLut {
    /// `GAMMA_LUT` and the blob the CRTC should show.
    wanted: Option<(smithay::reexports::drm::control::property::Handle, u64)>,
    /// The blob the commit in flight carries.
    in_flight: Option<u64>,
}

impl CrtcLut {
    /// A flip reached the screen. The blob it carried, if any: `wanted` is
    /// done when that was it.
    fn presented(&mut self) -> Option<u64> {
        let blob = self.in_flight.take()?;
        if self.wanted.is_some_and(|(_, wanted)| wanted == blob) {
            self.wanted = None;
        }
        Some(blob)
    }
}

/// Summary of a `Direct` frame's overlay contract for pipeline-level bypass
/// eligibility checks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DirectOverlayContract {
    overlay: Option<[i32; 4]>,
    overlay_extra: Option<[i32; 4]>,
    transparent: bool,
    key: Option<u64>,
    kept: bool,
}

impl DirectOverlayContract {
    fn from_direct(direct: &denial_stagecraft::plane_candidates::Direct) -> Self {
        Self {
            overlay: direct.overlay,
            overlay_extra: direct.overlay_extra,
            transparent: direct.transparent,
            key: direct.key,
            kept: direct.kept,
        }
    }
}

/// Pure pipeline-level eligibility check for zero-engine direct-scanout bypass.
#[derive(Clone, Copy, Debug)]
struct DirectBypassPipelineInputs {
    planes_on: bool,
    planes_disabled: bool,
    powering_off: bool,
    wake_modeset: bool,
    wake_frame_pending: bool,
    has_ready: bool,
    has_pending_refresh: bool,
    cursor: FrameCursor,
    scanning_cursor: FrameCursor,
    hardware_cursor_wanted: bool,
    has_baseline: bool,
    scanning_direct: Option<DirectOverlayContract>,
    /// `None` when no frame is in-flight; `Some(None)` when a composed frame
    /// is in-flight; `Some(Some(contract))` when a direct frame is in-flight.
    in_flight: Option<Option<DirectOverlayContract>>,
    overlay_on: bool,
    overlay_key: Option<u64>,
}

fn pipeline_direct_bypass_eligible(inputs: DirectBypassPipelineInputs) -> bool {
    if !inputs.planes_on
        || inputs.planes_disabled
        || inputs.powering_off
        || inputs.wake_modeset
        || inputs.wake_frame_pending
        || inputs.has_ready
        || inputs.has_pending_refresh
        || !inputs.has_baseline
    {
        return false;
    }
    if !matches!(inputs.cursor, FrameCursor::Absent | FrameCursor::Plane)
        || inputs.scanning_cursor != inputs.cursor
        || (inputs.cursor == FrameCursor::Plane) != inputs.hardware_cursor_wanted
    {
        return false;
    }
    let Some(scanning) = inputs.scanning_direct else {
        return false;
    };
    if let Some(in_flight) = inputs.in_flight {
        let Some(in_flight) = in_flight else {
            // A composed frame is in-flight to KMS: do not bypass.
            return false;
        };
        if in_flight.overlay != scanning.overlay
            || in_flight.overlay_extra != scanning.overlay_extra
            || in_flight.transparent != scanning.transparent
            || in_flight.key != scanning.key
        {
            return false;
        }
        if in_flight.overlay.is_some() && !in_flight.kept {
            return false;
        }
    }
    if scanning.overlay.is_some() {
        scanning.transparent
            && scanning.key.is_some()
            && inputs.overlay_on
            && inputs.overlay_key == scanning.key
    } else {
        true
    }
}

impl OutputPipeline {
    /// Whether KMS is powering this output's panel up or down.
    fn modeset_in_flight(&self) -> bool {
        matches!(self.kms_power_off, Some(KmsPowerOff::InFlight(_)))
            || (self.wake_frame_pending && self.frames.in_flight.is_some())
    }

    /// Updates the unsignaled-commit latch (`ScanoutLatch`) to match `direct`.
    fn sync_latched(&mut self, direct: Option<&denial_stagecraft::plane_candidates::Direct>) {
        let latch = direct
            .filter(|_| self.request.takes_in_fence())
            .and_then(|direct| direct.buffer.guard.as_ref()?.latch().cloned());
        if !match (&self.latched, &latch) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            (old, new) => old.is_none() && new.is_none(),
        } {
            if let Some(old) = self.latched.take() {
                old.set(false);
            }
            if let Some(new) = &latch {
                new.set(true);
            }
            self.latched = latch;
        }
    }

    fn direct_bypass_template(
        &self,
        scanouts: &[Scanout],
        cursor: FrameCursor,
        has_pending_refresh: bool,
    ) -> Option<(&DirectBypassBaseline, &denial_stagecraft::plane_candidates::Direct)> {
        let scanout = scanouts.get(self.scanout_index)?;
        let expected_bands = self
            .scanning_direct
            .as_ref()
            .map_or(0, |hold| hold.direct.overlay_count());
        let overlay_on = if expected_bands == 0 {
            scanout
                .overlays
                .iter()
                .any(|o| o.get().is_some_and(|ov| ov.on.get()))
        } else {
            (0..scanout.overlays.len()).all(|slot| {
                let on = scanout.overlays[slot]
                    .get()
                    .is_some_and(|ov| ov.on.get());
                on == (slot < expected_bands)
            })
        };
        let eligible = pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            planes_on: denial_core::environment::planes() == denial_core::environment::Planes::On,
            planes_disabled: self.planes.is_disabled(),
            powering_off: self.powering_off,
            wake_modeset: self.wake_modeset.is_some(),
            wake_frame_pending: self.wake_frame_pending,
            has_ready: self.frames.ready.is_some(),
            has_pending_refresh,
            cursor,
            scanning_cursor: self.scanning_cursor,
            hardware_cursor_wanted: self.cursor.as_ref().is_some_and(HardwareCursor::wanted),
            has_baseline: self.direct_bypass.is_some(),
            scanning_direct: self
                .scanning_direct
                .as_ref()
                .map(|hold| DirectOverlayContract::from_direct(&hold.direct)),
            in_flight: self.frames.in_flight.as_ref().map(|in_flight| {
                in_flight
                    .frame()
                    .direct
                    .as_ref()
                    .map(|hold| DirectOverlayContract::from_direct(&hold.direct))
            }),
            overlay_on,
            overlay_key: self.overlay_key,
        });
        if !eligible {
            return None;
        }
        Some((
            self.direct_bypass.as_ref()?,
            &self.scanning_direct.as_ref()?.direct,
        ))
    }

    fn idle_vrr_eligible(&self) -> bool {
        !self.powering_off
            && self.wake_modeset.is_none()
            && self.frames.in_flight.is_none()
            && self.frames.ready.is_none()
            // Single-plane direct scanout refreshes its client framebuffer directly;
            // direct frames with an active overlay skip idle VRR repeat.
            && self
                .scanning_direct
                .as_ref()
                .is_none_or(|hold| hold.direct.overlay.is_none() && hold.framebuffer.is_some())
    }

    fn next_vrr_refresh_at(&self) -> Option<Instant> {
        if !self.idle_vrr_eligible() {
            return None;
        }
        let due = self.last_scanout_at + self.vrr_hold?;
        Some(match self.vrr_retry_at {
            Some(retry_at) => due.max(retry_at),
            None => due,
        })
    }

    /// Recomputes `vrr_hold` after a seamless refresh switch (`switch.presented()`)
    /// or wake modeset reset (`switch.reset()`) and clears any stale retry backoff.
    fn update_vrr_hold_for_mode(&mut self, mode: &Mode) {
        update_vrr_hold_fields(
            self.vrr_min_hz,
            mode,
            &mut self.vrr_hold,
            &mut self.vrr_retry_at,
        );
    }

    /// Permanently disables idle VRR repeats after a non-transient KMS refusal
    /// so later refresh switches do not re-enable them.
    fn refuse_idle_vrr(&mut self) {
        refuse_idle_vrr_fields(
            &mut self.vrr_min_hz,
            &mut self.vrr_hold,
            &mut self.vrr_retry_at,
        );
    }
}

/// Room before the panel's longest wait, for the refresh to reach KMS.
const VRR_HOLD_MARGIN: Duration = Duration::from_millis(2);
/// Short backoff after a transient KMS busy error on an idle VRR repeat.
const VRR_REFRESH_RETRY_BACKOFF: Duration = Duration::from_millis(2);
/// The minimum assumed for a panel whose EDID states none.
const VRR_FALLBACK_MINIMUM_HZ: u32 = 60;

/// A variable refresh panel that waits past its minimum rate falls into the
/// driver's low frame rate compensation, which repeats frames on its own
/// schedule; the first frames after the wait then miss a refresh. Showing
/// the current frame again just inside the minimum keeps the panel in range.
fn vrr_hold_config(scanout: &Scanout) -> (Option<u32>, Option<Duration>) {
    if !scanout.output.vrr_enabled {
        return (None, None);
    }
    let edid = crate::output_color::minimum_refresh(scanout.surface.device_fd(), scanout.output.id);
    let minimum = edid.unwrap_or(VRR_FALLBACK_MINIMUM_HZ);
    let refresh = crate::presentation_clock::mode_timing(&scanout.shown_mode()).refresh;
    let hold = idle_vrr_hold(minimum, refresh);
    match hold {
        Some(hold) => info!(
            output = scanout.output.name,
            minimum_hz = minimum,
            from_edid = edid.is_some(),
            hold_ms = hold.as_secs_f64() * 1000.,
            "variable refresh output repeats its frame while idle"
        ),
        None => info!(
            output = scanout.output.name,
            minimum_hz = minimum,
            from_edid = edid.is_some(),
            "variable refresh output keeps no idle repeat: its minimum is its mode's rate"
        ),
    }
    (Some(minimum), hold)
}

fn update_vrr_hold_fields(
    vrr_min_hz: Option<u32>,
    mode: &Mode,
    vrr_hold: &mut Option<Duration>,
    vrr_retry_at: &mut Option<Instant>,
) {
    let refresh = crate::presentation_clock::mode_timing(mode).refresh;
    *vrr_hold = vrr_min_hz.and_then(|minimum| idle_vrr_hold(minimum, refresh));
    *vrr_retry_at = None;
}

fn refuse_idle_vrr_fields(
    vrr_min_hz: &mut Option<u32>,
    vrr_hold: &mut Option<Duration>,
    vrr_retry_at: &mut Option<Instant>,
) {
    *vrr_min_hz = None;
    *vrr_hold = None;
    *vrr_retry_at = None;
}

/// How long an idle variable refresh output shows one frame before it is
/// shown again: just inside `minimum_hz`. None when that is no longer than
/// one refresh of the shown mode: the panel has no slower rate to fall
/// below, and a repeat every refresh would only keep KMS busy while idle.
fn idle_vrr_hold(minimum_hz: u32, refresh: Option<Duration>) -> Option<Duration> {
    let hold = Duration::from_secs(1)
        .div_f64(f64::from(minimum_hz.max(1)))
        .saturating_sub(VRR_HOLD_MARGIN);
    (refresh.is_none_or(|refresh| hold > refresh)).then_some(hold)
}

use super::kms_state::render_ahead;

#[derive(Debug)]
struct WakeModeset {
    retry_at: Instant,
    failure_started_at: Option<Instant>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WakeFailureDisposition {
    first_failure: bool,
    recovery_required: bool,
}

impl WakeModeset {
    fn new(now: Instant) -> Self {
        Self {
            retry_at: now,
            failure_started_at: None,
        }
    }

    fn record_failure(&mut self, now: Instant) -> WakeFailureDisposition {
        let first_failure = self.failure_started_at.is_none();
        let failed_since = *self.failure_started_at.get_or_insert(now);
        self.retry_at = now + DPMS_WAKE_RETRY_INTERVAL;
        WakeFailureDisposition {
            first_failure,
            recovery_required: now.saturating_duration_since(failed_since)
                >= DPMS_WAKE_RECOVERY_TIMEOUT,
        }
    }
}

/// How far KMS is with turning an output off. The output stays in the
/// scheduler, and lit to the rest of Denial, until its panel is dark.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum KmsPowerOff {
    /// KMS took the commit then; its page-flip event is still to come.
    InFlight(Instant),
    Dark,
}

impl KmsPowerOff {
    /// Takes the CRTC's page-flip event, if it is the one that ends the
    /// power-off: how long the panel took. No frame is in flight then, and
    /// none may be retired by it.
    fn completed(&mut self, now: Instant) -> Option<Duration> {
        let Self::InFlight(since) = *self else {
            return None;
        };
        *self = Self::Dark;
        Some(now.saturating_duration_since(since))
    }

    /// Whether the panel is dark, or KMS had its time to say so: a dark
    /// output has no frozen frame to recover, and a wake must not wait for
    /// an event that never comes.
    fn over(&self, now: Instant) -> bool {
        match *self {
            Self::InFlight(since) => {
                presentation_stall_age(since, now, presentation_stall_timeout(true)).is_some()
            }
            Self::Dark => true,
        }
    }
}

#[derive(Debug)]
struct OutputSchedulerAudit {
    interval_started: Instant,
    output_ids: Vec<OutputId>,
    ready_tokens: Vec<u64>,
    ready_published_at: Vec<Option<Instant>>,
    fence_signaled_at: Vec<Option<Instant>>,
    render_deadlines: Vec<Option<Instant>>,
    last_sequences: Vec<Option<u32>>,
    last_presented_at: Vec<Option<Instant>>,
    submitted_at: Vec<Option<Instant>>,
    ready_published: u64,
    direct_bypass_frames: u64,
    retained_replay_frames: u64,
    ready_with_fence: u64,
    fence_signals: u64,
    real_submissions: u64,
    volition_scheduled_submissions: u64,
    presentations: u64,
    physical_presentations: u64,
    estimated_presentations: u64,
    last_completion_at: Vec<Option<Instant>>,
    completion_interval: AuditLatency,
    sequence_samples: u64,
    sequence_delta_total: u64,
    sequence_delta_max: u32,
    missed_vblanks: u64,
    stale_ready_drops: u64,
    late_successors: u64,
    missed_vblanks_by_output: Vec<u64>,
    ready_to_fence: AuditLatency,
    fence_to_submit: AuditLatency,
    ready_to_submit: AuditLatency,
    render_to_publish: AuditLatency,
    presentation_delivery: AuditLatency,
    presentation_to_submit: AuditLatency,
    submit_to_presentation: AuditLatency,
    target_to_presentation: AuditLatency,
    presentation_interval: AuditLatency,
    deadline_to_ready: AuditLatency,
    deadline_to_fence: AuditLatency,
    deadline_to_submit: AuditLatency,
    deadline_to_presentation: AuditLatency,
    target_to_presentation_by_output: Vec<AuditLatency>,
    deadline_to_presentation_by_output: Vec<AuditLatency>,
    presentation_interval_by_output: Vec<AuditLatency>,
    /// Frames shown a refresh or more after their target, per output, and the
    /// latest of them with the moment each stage finished.
    late_frames_by_output: Vec<u64>,
    worst_late_frame_by_output: Vec<Option<LateFrame>>,
}

/// One frame that reached the panel at least half a refresh after its
/// target. Each stage is the time it finished, in microseconds relative to
/// the target: negative is early.
#[derive(Clone, Copy, Debug)]
struct LateFrame {
    late_us: i64,
    interval_us: i64,
    render_deadline_us: i64,
    ready_us: Option<i64>,
    gpu_done_us: Option<i64>,
    submitted_us: Option<i64>,
}

impl LateFrame {
    /// The first stage past its limit: Flutter past its render deadline, the
    /// GPU or the submission past the target. Otherwise everything was in
    /// time and the panel latched the frame an edge later.
    fn slow_stage(&self) -> &'static str {
        if self
            .ready_us
            .is_some_and(|ready| ready > self.render_deadline_us)
        {
            "flutter"
        } else if self.gpu_done_us.is_some_and(|done| done > 0) {
            "gpu"
        } else if self.submitted_us.is_some_and(|submitted| submitted > 0) {
            "compositor"
        } else {
            "display"
        }
    }
}

fn relative_us(time: Instant, origin: Instant) -> i64 {
    if time >= origin {
        i64::try_from(time.duration_since(origin).as_micros()).unwrap_or(i64::MAX)
    } else {
        -i64::try_from(origin.duration_since(time).as_micros()).unwrap_or(i64::MAX)
    }
}

#[derive(Debug, Default)]
struct AuditLatency {
    samples: u64,
    total: Duration,
    max: Duration,
    values: Vec<Duration>,
}

#[derive(Clone, Copy, Debug, Default)]
struct AuditLatencySummary {
    average_us: f64,
    p50_us: f64,
    p95_us: f64,
    p99_us: f64,
    max_us: f64,
}

impl AuditLatency {
    fn record(&mut self, duration: Duration) {
        self.samples = self.samples.saturating_add(1);
        self.total = self.total.saturating_add(duration);
        self.max = self.max.max(duration);
        self.values.push(duration);
    }

    fn average_us(&self) -> f64 {
        if self.samples == 0 {
            return 0.0;
        }
        self.total.as_secs_f64() * 1_000_000.0 / self.samples as f64
    }

    fn summary(&mut self) -> AuditLatencySummary {
        if self.samples == 0 {
            return AuditLatencySummary::default();
        }
        self.values.sort_unstable();
        AuditLatencySummary {
            average_us: self.average_us(),
            p50_us: audit_percentile_us(&self.values, 50),
            p95_us: audit_percentile_us(&self.values, 95),
            p99_us: audit_percentile_us(&self.values, 99),
            max_us: self.max.as_secs_f64() * 1_000_000.0,
        }
    }

    fn clear(&mut self) {
        self.samples = 0;
        self.total = Duration::ZERO;
        self.max = Duration::ZERO;
        self.values.clear();
    }
}

fn audit_percentile_us(values: &[Duration], percentile: usize) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let rank = (values.len().saturating_mul(percentile).saturating_add(99) / 100)
        .saturating_sub(1)
        .min(values.len() - 1);
    values[rank].as_secs_f64() * 1_000_000.0
}

impl OutputSchedulerAudit {
    fn new(buffer_count: usize, output_ids: Vec<OutputId>) -> Self {
        let output_count = output_ids.len();
        Self {
            interval_started: Instant::now(),
            output_ids,
            ready_tokens: vec![0; buffer_count],
            ready_published_at: vec![None; buffer_count],
            fence_signaled_at: vec![None; buffer_count],
            render_deadlines: vec![None; buffer_count],
            last_sequences: vec![None; output_count],
            last_presented_at: vec![None; output_count],
            submitted_at: vec![None; output_count],
            ready_published: 0,
            direct_bypass_frames: 0,
            retained_replay_frames: 0,
            ready_with_fence: 0,
            fence_signals: 0,
            real_submissions: 0,
            volition_scheduled_submissions: 0,
            presentations: 0,
            physical_presentations: 0,
            estimated_presentations: 0,
            last_completion_at: vec![None; output_count],
            completion_interval: AuditLatency::default(),
            sequence_samples: 0,
            sequence_delta_total: 0,
            sequence_delta_max: 0,
            missed_vblanks: 0,
            stale_ready_drops: 0,
            late_successors: 0,
            missed_vblanks_by_output: vec![0; output_count],
            ready_to_fence: AuditLatency::default(),
            fence_to_submit: AuditLatency::default(),
            ready_to_submit: AuditLatency::default(),
            render_to_publish: AuditLatency::default(),
            presentation_delivery: AuditLatency::default(),
            presentation_to_submit: AuditLatency::default(),
            submit_to_presentation: AuditLatency::default(),
            target_to_presentation: AuditLatency::default(),
            presentation_interval: AuditLatency::default(),
            deadline_to_ready: AuditLatency::default(),
            deadline_to_fence: AuditLatency::default(),
            deadline_to_submit: AuditLatency::default(),
            deadline_to_presentation: AuditLatency::default(),
            target_to_presentation_by_output: std::iter::repeat_with(AuditLatency::default)
                .take(output_count)
                .collect(),
            deadline_to_presentation_by_output: std::iter::repeat_with(AuditLatency::default)
                .take(output_count)
                .collect(),
            presentation_interval_by_output: std::iter::repeat_with(AuditLatency::default)
                .take(output_count)
                .collect(),
            late_frames_by_output: vec![0; output_count],
            worst_late_frame_by_output: vec![None; output_count],
        }
    }

    fn record_direct_bypass(&mut self, index: usize, token: u64, render_deadline: Instant) {
        self.direct_bypass_frames = self.direct_bypass_frames.saturating_add(1);
        self.record_ready(index, token, false, Some(Instant::now()), render_deadline);
    }

    fn record_retained_replay(&mut self) {
        self.retained_replay_frames = self.retained_replay_frames.saturating_add(1);
    }

    fn record_ready(
        &mut self,
        index: usize,
        token: u64,
        has_fence: bool,
        rendered_at: Option<Instant>,
        render_deadline: Instant,
    ) {
        self.maybe_report();
        self.ready_published = self.ready_published.saturating_add(1);
        if has_fence {
            self.ready_with_fence = self.ready_with_fence.saturating_add(1);
        }
        let now = Instant::now();
        self.deadline_to_ready
            .record(now.saturating_duration_since(render_deadline));
        if !has_fence {
            self.deadline_to_fence
                .record(now.saturating_duration_since(render_deadline));
        }
        if let Some(rendered_at) = rendered_at {
            self.render_to_publish
                .record(now.saturating_duration_since(rendered_at));
        }
        if let Some(published_at) = self.ready_published_at.get_mut(index) {
            *published_at = Some(now);
        }
        if let Some(ready_token) = self.ready_tokens.get_mut(index) {
            *ready_token = token;
        }
        if let Some(signaled_at) = self.fence_signaled_at.get_mut(index) {
            *signaled_at = (!has_fence).then_some(now);
        }
        if let Some(deadline) = self.render_deadlines.get_mut(index) {
            *deadline = Some(render_deadline);
        }
    }

    fn record_fence_signal(&mut self, index: usize, token: u64) {
        if self.ready_tokens.get(index).copied() != Some(token)
            || self
                .fence_signaled_at
                .get(index)
                .is_none_or(Option::is_some)
        {
            return;
        }
        self.maybe_report();
        self.fence_signals = self.fence_signals.saturating_add(1);
        let now = Instant::now();
        if let Some(Some(published_at)) = self.ready_published_at.get(index) {
            self.ready_to_fence
                .record(now.duration_since(*published_at));
        }
        if let Some(Some(render_deadline)) = self.render_deadlines.get(index) {
            self.deadline_to_fence
                .record(now.saturating_duration_since(*render_deadline));
        }
        if let Some(signaled_at) = self.fence_signaled_at.get_mut(index) {
            *signaled_at = Some(now);
        }
    }

    fn record_real_submission(
        &mut self,
        output_index: usize,
        buffer_index: usize,
        submitted_at: Instant,
    ) {
        self.maybe_report();
        self.real_submissions = self.real_submissions.saturating_add(1);
        self.volition_scheduled_submissions = self.volition_scheduled_submissions.saturating_add(1);
        if let Some(Some(presented_at)) = self.last_presented_at.get(output_index) {
            self.presentation_to_submit
                .record(submitted_at.saturating_duration_since(*presented_at));
        }
        if let Some(pending) = self.submitted_at.get_mut(output_index) {
            debug_assert!(pending.is_none());
            *pending = Some(submitted_at);
        }
        if let Some(published_at) = self
            .ready_published_at
            .get(buffer_index)
            .and_then(|published_at| *published_at)
        {
            self.ready_to_submit
                .record(submitted_at.saturating_duration_since(published_at));
        }
        if let Some(signaled_at) = self
            .fence_signaled_at
            .get(buffer_index)
            .and_then(|signaled_at| *signaled_at)
        {
            self.fence_to_submit
                .record(submitted_at.saturating_duration_since(signaled_at));
        }
        if let Some(render_deadline) = self
            .render_deadlines
            .get(buffer_index)
            .and_then(|deadline| *deadline)
        {
            self.deadline_to_submit
                .record(submitted_at.saturating_duration_since(render_deadline));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_presentation(
        &mut self,
        output_index: usize,
        buffer_index: Option<usize>,
        observed_at: Instant,
        tick: &FrameTick,
        sequence: Option<u64>,
        physical_timestamp: bool,
        wake_from_idle: bool,
    ) {
        let render_deadline = tick.render_deadline;
        let presentation_target = tick.presentation_target;
        self.maybe_report();
        self.presentations = self.presentations.saturating_add(1);
        let delivered_at = Instant::now();
        if let Some(last) = self.last_completion_at.get_mut(output_index) {
            if let Some(previous) = last.replace(delivered_at) {
                self.completion_interval
                    .record(delivered_at.saturating_duration_since(previous));
            }
        }
        if physical_timestamp {
            if !wake_from_idle {
                self.record_lateness(output_index, buffer_index, observed_at, tick);
            }
            self.physical_presentations += 1;
            self.presentation_delivery
                .record(delivered_at.saturating_duration_since(observed_at));
            if let Some(submitted_at) = self
                .submitted_at
                .get_mut(output_index)
                .and_then(Option::take)
            {
                self.submit_to_presentation
                    .record(observed_at.saturating_duration_since(submitted_at));
            }
            self.target_to_presentation
                .record(observed_at.saturating_duration_since(presentation_target));
            self.deadline_to_presentation
                .record(observed_at.saturating_duration_since(render_deadline));
            if let Some(latency) = self.target_to_presentation_by_output.get_mut(output_index) {
                latency.record(observed_at.saturating_duration_since(presentation_target));
            }
            if let Some(latency) = self
                .deadline_to_presentation_by_output
                .get_mut(output_index)
            {
                latency.record(observed_at.saturating_duration_since(render_deadline));
            }
            if let Some(presented_at) = self.last_presented_at.get_mut(output_index) {
                if let Some(previous) = *presented_at {
                    let interval = observed_at.saturating_duration_since(previous);
                    self.presentation_interval.record(interval);
                    if let Some(latency) =
                        self.presentation_interval_by_output.get_mut(output_index)
                    {
                        latency.record(interval);
                    }
                }
                *presented_at = Some(observed_at);
            }
        } else {
            self.estimated_presentations += 1;
            // An estimate must not bridge physical latency/sequence samples.
            if let Some(last) = self.last_presented_at.get_mut(output_index) {
                *last = None;
            }
            if let Some(pending) = self.submitted_at.get_mut(output_index) {
                *pending = None;
            }
        }
        let Some(sequence) = sequence.map(|sequence| sequence as u32) else {
            if let Some(last) = self.last_sequences.get_mut(output_index) {
                *last = None;
            }
            return;
        };
        let Some(last_sequence) = self.last_sequences.get_mut(output_index) else {
            return;
        };
        if let Some(previous) = *last_sequence {
            let delta = sequence.wrapping_sub(previous);
            self.sequence_samples = self.sequence_samples.saturating_add(1);
            self.sequence_delta_total = self.sequence_delta_total.saturating_add(u64::from(delta));
            self.sequence_delta_max = self.sequence_delta_max.max(delta);
        }
        *last_sequence = Some(sequence);
    }

    fn record_lateness(
        &mut self,
        output_index: usize,
        buffer_index: Option<usize>,
        observed_at: Instant,
        tick: &FrameTick,
    ) {
        let target = tick.presentation_target;
        let late_us = relative_us(observed_at, target);
        let interval_us = i64::try_from(tick.nominal_interval.as_micros()).unwrap_or(i64::MAX);
        if late_us < interval_us / 2 {
            return;
        }
        // Refreshes this frame missed after its own target. The sequence gap
        // between two presentations would also count the refreshes an idle
        // screen had nothing to show.
        let missed = u64::try_from((late_us + interval_us / 2) / interval_us.max(1)).unwrap_or(0);
        self.missed_vblanks = self.missed_vblanks.saturating_add(missed);
        if let Some(count) = self.missed_vblanks_by_output.get_mut(output_index) {
            *count = count.saturating_add(missed);
        }
        let stage = |times: &[Option<Instant>]| {
            buffer_index
                .and_then(|index| times.get(index).copied().flatten())
                .map(|time| relative_us(time, target))
        };
        let frame = LateFrame {
            late_us,
            interval_us,
            render_deadline_us: relative_us(tick.render_deadline, target),
            ready_us: stage(&self.ready_published_at),
            gpu_done_us: stage(&self.fence_signaled_at),
            submitted_us: self
                .submitted_at
                .get(output_index)
                .copied()
                .flatten()
                .map(|time| relative_us(time, target)),
        };
        if let Some(count) = self.late_frames_by_output.get_mut(output_index) {
            *count = count.saturating_add(1);
        }
        if let Some(worst) = self.worst_late_frame_by_output.get_mut(output_index)
            && worst.is_none_or(|worst| frame.late_us > worst.late_us)
        {
            *worst = Some(frame);
        }
    }

    /// Names the stage that made frames late, once per output and interval.
    fn report_late_frames(&self, interval: Duration) {
        let microseconds =
            |value: Option<i64>| value.map_or_else(|| "-".to_owned(), |v| v.to_string());
        for (index, output) in self.output_ids.iter().enumerate() {
            let (Some(&count), Some(Some(worst))) = (
                self.late_frames_by_output.get(index),
                self.worst_late_frame_by_output.get(index),
            ) else {
                continue;
            };
            warn!(
                target: "deniald::render_audit",
                source = "late_frames",
                output = output.0,
                interval_ms = interval.as_millis(),
                late_frames = count,
                slow_stage = worst.slow_stage(),
                worst_late_us = worst.late_us,
                refresh_us = worst.interval_us,
                render_deadline_us = worst.render_deadline_us,
                flutter_ready_us = %microseconds(worst.ready_us),
                gpu_done_us = %microseconds(worst.gpu_done_us),
                submitted_us = %microseconds(worst.submitted_us),
                "frames reached the panel a refresh late; stage times are relative to the frame's target"
            );
        }
    }

    fn per_output_timing_description(&mut self) -> String {
        use std::fmt::Write as _;

        if self.output_ids.is_empty() {
            return "-".to_owned();
        }
        let mut description = String::new();
        for (index, output) in self.output_ids.iter().enumerate() {
            let interval = self
                .presentation_interval_by_output
                .get_mut(index)
                .map_or_else(AuditLatencySummary::default, AuditLatency::summary);
            let deadline = self
                .deadline_to_presentation_by_output
                .get_mut(index)
                .map_or_else(AuditLatencySummary::default, AuditLatency::summary);
            let target = self
                .target_to_presentation_by_output
                .get_mut(index)
                .map_or_else(AuditLatencySummary::default, AuditLatency::summary);
            let missed = self
                .missed_vblanks_by_output
                .get(index)
                .copied()
                .unwrap_or_default();
            if index > 0 {
                description.push(',');
            }
            let _ = write!(
                description,
                "{}:interval_p50={:.0}/p95={:.0}/p99={:.0}/max={:.0};deadline_p99={:.0};target_late_p99={:.0};missed={missed}",
                output.0,
                interval.p50_us,
                interval.p95_us,
                interval.p99_us,
                interval.max_us,
                deadline.p99_us,
                target.p99_us,
            );
        }
        description
    }

    fn maybe_report(&mut self) {
        let elapsed = self.interval_started.elapsed();
        if elapsed < OUTPUT_SCHEDULER_AUDIT_INTERVAL {
            return;
        }

        let ready_to_fence = self.ready_to_fence.summary();
        let fence_to_submit = self.fence_to_submit.summary();
        let ready_to_submit = self.ready_to_submit.summary();
        let render_to_publish = self.render_to_publish.summary();
        let presentation_delivery = self.presentation_delivery.summary();
        let presentation_to_submit = self.presentation_to_submit.summary();
        let submit_to_presentation = self.submit_to_presentation.summary();
        let target_to_presentation = self.target_to_presentation.summary();
        let presentation_interval = self.presentation_interval.summary();
        let completion_interval = self.completion_interval.summary();
        let deadline_to_ready = self.deadline_to_ready.summary();
        let deadline_to_fence = self.deadline_to_fence.summary();
        let deadline_to_submit = self.deadline_to_submit.summary();
        let deadline_to_presentation = self.deadline_to_presentation.summary();
        let per_output_timing = self.per_output_timing_description();

        info!(
            target: "deniald::render_audit",
            source = "output_scheduler",
            interval_ms = elapsed.as_secs_f64() * 1_000.0,
            ready_published = self.ready_published,
            direct_bypass_frames = self.direct_bypass_frames,
            retained_replay_frames = self.retained_replay_frames,
            ready_with_fence = self.ready_with_fence,
            fence_signals = self.fence_signals,
            real_submissions = self.real_submissions,
            volition_scheduled_submissions = self.volition_scheduled_submissions,
            presentations = self.presentations,
            physical_presentations = self.physical_presentations,
            estimated_presentations = self.estimated_presentations,
            completion_interval_samples = self.completion_interval.samples,
            completion_interval_avg_us = completion_interval.average_us,
            completion_interval_p50_us = completion_interval.p50_us,
            completion_interval_p95_us = completion_interval.p95_us,
            completion_interval_max_us = completion_interval.max_us,
            physical_interval_samples = self.presentation_interval.samples,
            sequence_samples = self.sequence_samples,
            sequence_delta_avg = if self.sequence_samples == 0 {
                0.0
            } else {
                self.sequence_delta_total as f64 / self.sequence_samples as f64
            },
            sequence_delta_max = self.sequence_delta_max,
            missed_vblanks = self.missed_vblanks,
            stale_ready_drops = self.stale_ready_drops,
            late_successors = self.late_successors,
            per_output_timing = %per_output_timing,
            ready_to_fence_avg_us = ready_to_fence.average_us,
            ready_to_fence_p95_us = ready_to_fence.p95_us,
            ready_to_fence_p99_us = ready_to_fence.p99_us,
            ready_to_fence_max_us = ready_to_fence.max_us,
            fence_to_submit_avg_us = fence_to_submit.average_us,
            fence_to_submit_p95_us = fence_to_submit.p95_us,
            fence_to_submit_p99_us = fence_to_submit.p99_us,
            fence_to_submit_max_us = fence_to_submit.max_us,
            ready_to_submit_avg_us = ready_to_submit.average_us,
            ready_to_submit_p95_us = ready_to_submit.p95_us,
            ready_to_submit_p99_us = ready_to_submit.p99_us,
            ready_to_submit_max_us = ready_to_submit.max_us,
            render_to_publish_avg_us = render_to_publish.average_us,
            render_to_publish_p95_us = render_to_publish.p95_us,
            render_to_publish_p99_us = render_to_publish.p99_us,
            render_to_publish_max_us = render_to_publish.max_us,
            presentation_delivery_avg_us = presentation_delivery.average_us,
            presentation_delivery_p95_us = presentation_delivery.p95_us,
            presentation_delivery_p99_us = presentation_delivery.p99_us,
            presentation_delivery_max_us = presentation_delivery.max_us,
            presentation_to_submit_avg_us = presentation_to_submit.average_us,
            presentation_to_submit_p95_us = presentation_to_submit.p95_us,
            presentation_to_submit_p99_us = presentation_to_submit.p99_us,
            presentation_to_submit_max_us = presentation_to_submit.max_us,
            submit_to_presentation_avg_us = submit_to_presentation.average_us,
            submit_to_presentation_p95_us = submit_to_presentation.p95_us,
            submit_to_presentation_p99_us = submit_to_presentation.p99_us,
            submit_to_presentation_max_us = submit_to_presentation.max_us,
            target_to_presentation_avg_us = target_to_presentation.average_us,
            target_to_presentation_p50_us = target_to_presentation.p50_us,
            target_to_presentation_p95_us = target_to_presentation.p95_us,
            target_to_presentation_p99_us = target_to_presentation.p99_us,
            target_to_presentation_max_us = target_to_presentation.max_us,
            presentation_interval_avg_us = presentation_interval.average_us,
            presentation_interval_p50_us = presentation_interval.p50_us,
            presentation_interval_p95_us = presentation_interval.p95_us,
            presentation_interval_p99_us = presentation_interval.p99_us,
            presentation_interval_max_us = presentation_interval.max_us,
            deadline_to_ready_avg_us = deadline_to_ready.average_us,
            deadline_to_ready_p50_us = deadline_to_ready.p50_us,
            deadline_to_ready_p95_us = deadline_to_ready.p95_us,
            deadline_to_ready_p99_us = deadline_to_ready.p99_us,
            deadline_to_ready_max_us = deadline_to_ready.max_us,
            deadline_to_fence_avg_us = deadline_to_fence.average_us,
            deadline_to_fence_p50_us = deadline_to_fence.p50_us,
            deadline_to_fence_p95_us = deadline_to_fence.p95_us,
            deadline_to_fence_p99_us = deadline_to_fence.p99_us,
            deadline_to_fence_max_us = deadline_to_fence.max_us,
            deadline_to_submit_avg_us = deadline_to_submit.average_us,
            deadline_to_submit_p50_us = deadline_to_submit.p50_us,
            deadline_to_submit_p95_us = deadline_to_submit.p95_us,
            deadline_to_submit_p99_us = deadline_to_submit.p99_us,
            deadline_to_submit_max_us = deadline_to_submit.max_us,
            deadline_to_presentation_avg_us = deadline_to_presentation.average_us,
            deadline_to_presentation_p50_us = deadline_to_presentation.p50_us,
            deadline_to_presentation_p95_us = deadline_to_presentation.p95_us,
            deadline_to_presentation_p99_us = deadline_to_presentation.p99_us,
            deadline_to_presentation_max_us = deadline_to_presentation.max_us,
            "Denial/Volition output scheduler audit"
        );
        self.report_late_frames(elapsed);

        self.interval_started = Instant::now();
        self.ready_published = 0;
        self.direct_bypass_frames = 0;
        self.retained_replay_frames = 0;
        self.ready_with_fence = 0;
        self.fence_signals = 0;
        self.real_submissions = 0;
        self.volition_scheduled_submissions = 0;
        self.presentations = 0;
        self.physical_presentations = 0;
        self.estimated_presentations = 0;
        self.completion_interval.clear();
        self.sequence_samples = 0;
        self.sequence_delta_total = 0;
        self.sequence_delta_max = 0;
        self.missed_vblanks = 0;
        self.stale_ready_drops = 0;
        self.late_successors = 0;
        self.missed_vblanks_by_output.fill(0);
        self.late_frames_by_output.fill(0);
        self.worst_late_frame_by_output.fill(None);
        self.ready_to_fence.clear();
        self.fence_to_submit.clear();
        self.ready_to_submit.clear();
        self.render_to_publish.clear();
        self.presentation_delivery.clear();
        self.presentation_to_submit.clear();
        self.submit_to_presentation.clear();
        self.target_to_presentation.clear();
        self.presentation_interval.clear();
        self.deadline_to_ready.clear();
        self.deadline_to_fence.clear();
        self.deadline_to_submit.clear();
        self.deadline_to_presentation.clear();
        for latency in &mut self.target_to_presentation_by_output {
            latency.clear();
        }
        for latency in &mut self.deadline_to_presentation_by_output {
            latency.clear();
        }
        for latency in &mut self.presentation_interval_by_output {
            latency.clear();
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CursorSyncSignature {
    runtime_revision: (u64, bool, bool),
    look_generation: u64,
    look_present: bool,
    correction_enabled: bool,
    hdr_generation: u64,
    pipeline_count: usize,
    pipelines_hash: u64,
    touched_demand_hash: u64,
}

pub(super) struct OutputScheduler {
    volition: Volition,
    volition_events: VolitionEvents,
    pipelines: Vec<OutputPipeline>,
    /// Outputs whose KMS commit succeeded in the current submit pass. Keeping
    /// this allocation lets the Wayland frontend route every window once and
    /// flush clients once, even when one raster batch touches several CRTCs.
    /// Page flips retired by one calloop dispatch, published to Wayland as one
    /// batch so Space refresh and socket flushing do not scale with outputs.
    presented_outputs: Vec<PresentedOutput>,
    /// One Flutter render fence per native output slot. Pipelines borrow it only
    /// for their synchronous atomic ioctl; no Arc allocation or refcount is
    /// needed to fan a frame out across independently clocked outputs.
    ready_fences: Vec<OutputReadyFences>,
    /// Lazy fence watches created when an unwatched `IN_FENCE_FD` frame is
    /// discarded or rejected before KMS can consume its fence.
    pending_fence_watches: Vec<ReadyFenceWatch>,
    audit_stride: usize,
    audit: Option<OutputSchedulerAudit>,
    /// Buffer ownership retained while every physical output is DPMS-off.
    /// Flutter's independent-scanout broker requires one initial owner, and
    /// parking it also gives the first waking output a truthful framebuffer.
    parked: Vec<(OutputId, usize)>,
    presented_frames: u64,
    /// Zero-engine direct-scanout frames published without waking Flutter.
    direct_bypass_frames: u64,
    /// Periodic low-noise info log state for live bypass verification.
    direct_bypass_report_at: Instant,
    direct_bypass_reported: u64,
    /// Zero-engine Stagecraft retained scene replay frames published without
    /// waking Flutter.
    retained_replay_frames: u64,
    retained_replay_report_at: Instant,
    retained_replay_reported: u64,
    delivery_trace: Option<DeliveryTrace>,
    render_ahead: bool,
    /// Seamless refresh switching, per output that has rates to switch
    /// between; kept while the output is off.
    refresh: Vec<(OutputId, RefreshSwitch)>,
    /// Outputs whose rates were looked for, once each: at the start for the
    /// outputs that are on, at the first lit frame for the others.
    refresh_probed: Vec<OutputId>,
    /// Outputs whose shown mode changed, for the caller to follow.
    refresh_changes: Vec<(OutputId, Mode)>,
    /// Whether clients heard of the rates since this scheduler began.
    refresh_announced: bool,
    /// Last settled cursor-sync inputs, to skip `plane_cursors()` when idle.
    last_cursor_sync: Option<CursorSyncSignature>,
    /// Gamma LUT blobs flips showed, for the gamma controller to let older
    /// ones go (`take_presented_luts`).
    presented_luts: Vec<(OutputId, u64)>,
}

/// Whether a `Direct` frame uses Stagecraft's retained scene replay path
/// (inset backing strip or static hardware underlay with an active overlay)
/// rather than zero-Stagecraft client direct-scanout bypass.
fn direct_uses_retained_replay(direct: &plane_candidates::Direct) -> bool {
    direct.overlay.is_some() && (direct.strip.is_some() || direct.underlay.is_some())
}

#[allow(clippy::too_many_arguments)]
fn pipeline_retained_replay_eligible(
    powering_off: bool,
    render_available: bool,
    render_ahead: bool,
    vrr: bool,
    scanning_direct: bool,
    in_flight_direct: bool,
    ready_direct: bool,
    cursor_matches: bool,
) -> bool {
    !powering_off
        && (render_available || (render_ahead && !vrr))
        && !scanning_direct
        && !in_flight_direct
        && !ready_direct
        && cursor_matches
}

impl OutputScheduler {
    fn cursor_sync_signature(
        &self,
        runtime: &FlutterRuntime,
        pools: &OutputSwapchains,
        events: &RuntimeState,
        demand: &CaptureCursorDemand,
    ) -> CursorSyncSignature {
        let mut pipelines_hasher = DefaultHasher::new();
        for pipe in &self.pipelines {
            let id = pipe.output_id;
            id.0.hash(&mut pipelines_hasher);
            pipe.cursor.is_some().hash(&mut pipelines_hasher);
            pipe.cursor
                .as_ref()
                .is_some_and(HardwareCursor::wanted)
                .hash(&mut pipelines_hasher);
            pipe.powering_off.hash(&mut pipelines_hasher);
            pipe.wake_modeset.is_some().hash(&mut pipelines_hasher);
            demand.wants_cursor(id).hash(&mut pipelines_hasher);
            demand.wants_none(id).hash(&mut pipelines_hasher);
            events
                .fingerprint
                .exclusive_for(id)
                .hash(&mut pipelines_hasher);
            pools
                .for_output(id)
                .and_then(|pool| pool.plane_color.as_ref().map(|p| p.shows()))
                .hash(&mut pipelines_hasher);
        }
        let mut touched_hasher = DefaultHasher::new();
        for id in runtime.cursor_touched_outputs() {
            id.0.hash(&mut touched_hasher);
            demand.wants_cursor(id).hash(&mut touched_hasher);
            demand.wants_none(id).hash(&mut touched_hasher);
        }
        CursorSyncSignature {
            runtime_revision: runtime.cursor_sync_revision(),
            look_generation: crate::output_color::desktop_lut_generation(),
            look_present: crate::output_color::desktop_look_present(),
            correction_enabled: crate::output_color::correction_enabled(),
            hdr_generation: crate::output_color::hdr_generation(),
            pipeline_count: self.pipelines.len(),
            pipelines_hash: pipelines_hasher.finish(),
            touched_demand_hash: touched_hasher.finish(),
        }
    }

    /// Shows the cursor on the cursor plane of every output it touches, or on
    /// none: the scene draws it everywhere or nowhere. Across a seam each
    /// output places the same image partly beyond its edge.
    ///
    /// Captures decide the rest. One that wants the cursor gets it drawn into
    /// the image. One that wants none takes a plane frame as it is; without a
    /// plane, the scene holds the cursor back until it has been served.
    pub(super) fn sync_cursor(
        &mut self,
        runtime: &mut FlutterRuntime,
        pools: &OutputSwapchains,
        events: &RuntimeState,
        demand: &CaptureCursorDemand,
    ) {
        let signature = self.cursor_sync_signature(runtime, pools, events, demand);
        if self.last_cursor_sync == Some(signature) && !self.cursor_pending() {
            return;
        }
        let sprites = runtime.plane_cursors();
        let eligible = |pipe: &OutputPipeline| {
            let id = pipe.output_id;
            pipe.cursor.is_some()
                && !pipe.powering_off
                && pipe.wake_modeset.is_none()
                && !demand.wants_cursor(id)
                && !events.fingerprint.exclusive_for(id)
                && crate::output_color::hdr_output(id).is_none()
        };
        let all_eligible = !sprites.is_empty()
            && sprites.iter().all(|sprite| {
                self.pipelines
                    .iter()
                    .find(|pipe| pipe.output_id == sprite.output)
                    .is_some_and(eligible)
            });
        let look = crate::output_color::desktop_lut().map(|lut| hardware_cursor::CursorLook {
            generation: crate::output_color::desktop_lut_generation(),
            lut,
        });
        let mut selected = Vec::new();
        let mut complete = all_eligible;
        for pipe in &mut self.pipelines {
            let id = pipe.output_id;
            let Some(plane) = pipe.cursor.as_mut() else {
                continue;
            };
            let wanted = sprites
                .iter()
                .find(|sprite| sprite.output == id)
                .filter(|_| all_eligible);
            let pool = pools.for_output(id);
            let gamut = pool
                .and_then(|pool| {
                    pool.plane_color
                        .as_ref()
                        .and_then(|p| p.cursor_gamut())
                        .or_else(|| pool.color.map(|c| c.matrix))
                })
                .filter(|_| crate::output_color::correction_enabled());
            // A CRTC that shows the grade grades the cursor plane too.
            let look = look
                .as_ref()
                .filter(|_| crate::output_color::crtc_grade(id).is_none());
            if plane.select(wanted, gamut, look) {
                selected.push(id);
            } else if wanted.is_some() {
                complete = false;
            }
        }
        if !complete {
            // One output cannot show its part: the scene draws the cursor.
            for pipe in &mut self.pipelines {
                if selected.contains(&pipe.output_id)
                    && let Some(plane) = pipe.cursor.as_mut()
                {
                    plane.select(None, None, None);
                }
            }
            selected.clear();
        }
        let withhold = selected.is_empty() && {
            let mut wants_none = false;
            let mut wants_cursor = false;
            for id in runtime.cursor_touched_outputs() {
                wants_none |= demand.wants_none(id);
                wants_cursor |= demand.wants_cursor(id);
            }
            wants_none && !wants_cursor
        };
        runtime.select_cursor_planes(selected);
        runtime.withhold_cursor(withhold);
        self.last_cursor_sync = (complete == all_eligible)
            .then(|| self.cursor_sync_signature(runtime, pools, events, demand));
    }

    /// An idle variable refresh output shows its current frame again before
    /// the panel waits past its minimum rate. Only while nothing of its own is
    /// on the way to KMS: no ready frame, none in Volition.
    pub(super) fn refresh_idle_vrr(
        &mut self,
        swapchains: &OutputSwapchains,
        scanouts: &[Scanout],
        now: Instant,
    ) {
        for pipeline in &mut self.pipelines {
            let Some(due) = pipeline.next_vrr_refresh_at() else {
                continue;
            };
            if now < due {
                continue;
            }
            let Some(scanout) = scanouts.get(pipeline.scanout_index) else {
                continue;
            };
            let result = if let Some(hold) = pipeline.scanning_direct.as_ref() {
                if hold.direct.overlay.is_some() {
                    continue;
                }
                let Some(client_fb) = hold.framebuffer.as_ref() else {
                    continue;
                };
                let commit = hold.commit();
                let request = pipeline
                    .request
                    .with_primary(commit.source, commit.crtc, commit.colour);
                request.refresh(scanout.surface.device_fd().as_fd(), client_fb.handle(), None)
            } else {
                let Some(framebuffer) = swapchains.framebuffer(pipeline.output_id, pipeline.scanning)
                else {
                    continue;
                };
                pipeline
                    .request
                    .refresh(scanout.surface.device_fd().as_fd(), framebuffer, None)
            };
            match result {
                Ok(()) => {
                    pipeline.last_scanout_at = now;
                    pipeline.vrr_retry_at = None;
                }
                // The previous refresh or a cursor update is still latching.
                Err(error)
                    if matches!(
                        error.raw_os_error(),
                        Some(libc::EBUSY | libc::EAGAIN | libc::EINTR)
                    ) =>
                {
                    pipeline.vrr_retry_at = Some(now + VRR_REFRESH_RETRY_BACKOFF);
                }
                Err(error) => {
                    warn!(
                        output = scanout.output.name,
                        %error,
                        "idle variable refresh repeat refused; the panel may fall below its range"
                    );
                    pipeline.refuse_idle_vrr();
                }
            }
        }
    }

    /// Wakes the loop for the next idle variable refresh repeat.
    pub(super) fn limit_vrr_refresh_timeout(&self, now: Instant, timeout: Duration) -> Duration {
        self.pipelines
            .iter()
            .filter_map(|pipeline| {
                let due = pipeline.next_vrr_refresh_at()?;
                Some(due.saturating_duration_since(now))
            })
            .fold(timeout, Duration::min)
    }

    /// Moves an idle output's hardware cursor. On a variable refresh output
    /// the move goes out with the current frame as one flip: the panel holds
    /// its refresh until a flip, so a cursor-only commit would wait for it
    /// and the cursor would move at the panel's idle rate.
    pub(super) fn cursor_tick(
        &mut self,
        id: OutputId,
        swapchains: &OutputSwapchains,
        scanouts: &[Scanout],
        now: Instant,
    ) {
        let Some(p) = self.pipelines.iter_mut().find(|p| {
            p.output_id == id
                && !p.powering_off
                && p.frames.in_flight.is_none()
                && p.frames.ready.is_none()
        }) else {
            return;
        };
        let Some(c) = p.cursor.as_mut() else {
            return;
        };
        // A flip would show the output buffer over a direct frame's client.
        let flip = p
            .vrr_hold
            .and((p.wake_modeset.is_none() && p.scanning_direct.is_none()).then_some(()))
            .and_then(|()| {
                Some((
                    scanouts.get(p.scanout_index)?,
                    swapchains.framebuffer(p.output_id, p.scanning)?,
                ))
            });
        let Some((scanout, framebuffer)) = flip else {
            c.move_only();
            return;
        };
        let request = &p.request;
        let mut flipped = false;
        c.move_with(|cursor| {
            request
                .refresh(
                    scanout.surface.device_fd().as_fd(),
                    framebuffer,
                    Some(cursor),
                )
                .inspect(|()| flipped = true)
        });
        if flipped {
            p.last_scanout_at = now;
            p.vrr_retry_at = None;
        }
    }
    pub(super) fn cursor_pending(&self) -> bool {
        self.pipelines
            .iter()
            .any(|p| p.cursor.as_ref().is_some_and(HardwareCursor::pending))
    }
    pub(super) fn new(
        drm: &DrmDevice,
        volition_events: VolitionEvents,
        scanouts: &[Scanout],
        swapchains: &OutputSwapchains,
        runtime: &mut FlutterRuntime,
        events: &mut RuntimeState,
    ) -> Result<Self, Box<dyn Error>> {
        let powered_outputs = scanouts.iter().filter(|scanout| scanout.powered).count();
        runtime.select_cursor_planes(Vec::new());
        runtime.enable_kms_frame_clock();
        runtime.set_outputs_visible(powered_outputs > 0)?;
        let report_events = volition_events.clone();
        let presentation = Volition::new(
            drm.as_fd(),
            scanouts.len().max(1),
            cpu_scheduling::promote_volition_thread,
            move |event| report_events.report(event),
        )?;
        let pipelines = scanouts
            .iter()
            .enumerate()
            .filter(|(_, scanout)| scanout.powered)
            .map(|(scanout_index, scanout)| {
                let pool = swapchains
                    .for_output(scanout.output.id)
                    .ok_or("output scheduler has no native framebuffer pool")?;
                // Enabling or disabling a hardware overlay plane on amdgpu
                // forces a global modeset lock and full DC update across all
                // CRTCs, stalling animations. Keep amdgpu outputs single-plane
                // (bare primary direct scanout or composed frames).
                plane_candidates::allow_overlay(
                    pool.render_view_id.get(),
                    !is_amdgpu(scanout.surface.device_fd()),
                );
                let (vrr_min_hz, vrr_hold) = vrr_hold_config(scanout);
                Ok(OutputPipeline {
                    cursor: HardwareCursor::discover(scanout),
                    planes: PlaneProbe::new(scanout),
                    output_id: scanout.output.id,
                    scanout_index,
                    scanning: pool.current,
                    scanning_direct: None,
                    direct_bypass: None,
                    latched: None,
                    overlay_key: None,
                    overlay_takes_in_fence: scanout.overlays_take_in_fence(),
                    scanning_cursor: FrameCursor::Absent,
                    frames: OutputPipelineFrames::default(),
                    powering_off: false,
                    kms_power_off: None,
                    wake_modeset: None,
                    wake_frame_pending: false,
                    request: plane_commit(scanout, pool.size)?,
                    blanking: crate::presentation_clock::mode_timing(&scanout.shown_mode())
                        .blanking_limit,
                    latch_lead: AdaptiveSubmitLead::default(),
                    last_presented_edge: None,
                    vrr: scanout.output.vrr_enabled,
                    vrr_min_hz,
                    vrr_hold,
                    vrr_retry_at: None,
                    last_scanout_at: Instant::now(),
                    crtc_lut: CrtcLut::default(),
                })
            })
            .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
        let parked = scanouts
            .iter()
            .filter(|scanout| !scanout.powered)
            .map(|scanout| {
                swapchains
                    .for_output(scanout.output.id)
                    .map(|pool| (scanout.output.id, pool.current))
                    .ok_or("powered-off output has no native framebuffer pool")
            })
            .collect::<Result<Vec<_>, _>>()?;
        let audit_stride = swapchains
            .outputs
            .iter()
            .map(|pool| pool.buffers.len())
            .max()
            .unwrap_or(1);
        let ready_fences = swapchains
            .outputs
            .iter()
            .map(|pool| OutputReadyFences {
                output_id: pool.output_id,
                render_view_id: pool.render_view_id,
                configuration_generation: pool.configuration_generation,
                size: pool.size,
                slots: std::iter::repeat_with(ReadyFenceSlot::default)
                    .take(pool.buffers.len())
                    .collect(),
            })
            .collect();
        events.pending.clear();
        events.completed_page_flips.clear();
        if powered_outputs > 0 {
            info!(
                powered_outputs,
                pool_outputs = scanouts.len(),
                "enabled native output pipelines"
            );
        } else {
            info!(
                pool_outputs = scanouts.len(),
                "parked native output buffers while every output is powered off"
            );
        }
        let audit = render_audit_enabled().then(|| {
            OutputSchedulerAudit::new(
                audit_stride * scanouts.len(),
                pipelines
                    .iter()
                    .map(|pipeline| pipeline.output_id)
                    .collect(),
            )
        });
        let render_ahead = render_ahead();
        if render_ahead {
            info!("outputs render ahead unconditionally (DENIAL_RENDER_AHEAD=1)");
        }
        let refresh_probed = pipelines
            .iter()
            .map(|pipeline| pipeline.output_id)
            .collect();
        let refresh = pipelines
            .iter()
            .filter_map(|pipeline| {
                let scanout = &scanouts[pipeline.scanout_index];
                let pool = swapchains.for_output(pipeline.output_id)?;
                let framebuffer = pool.buffers.get(pool.current)?.framebuffer();
                RefreshSwitch::discover(drm, scanout, &pipeline.request, framebuffer)
                    .map(|switch| (pipeline.output_id, switch))
            })
            .collect();
        Ok(Self {
            volition: presentation,
            volition_events,
            pipelines,
            presented_outputs: Vec::with_capacity(scanouts.len()),
            ready_fences,
            pending_fence_watches: Vec::new(),
            audit_stride,
            audit,
            parked,
            presented_frames: 0,
            direct_bypass_frames: 0,
            direct_bypass_report_at: Instant::now(),
            direct_bypass_reported: 0,
            retained_replay_frames: 0,
            retained_replay_report_at: Instant::now(),
            retained_replay_reported: 0,
            delivery_trace: DeliveryTrace::from_environment(),
            render_ahead,
            refresh,
            refresh_probed,
            refresh_changes: Vec::new(),
            refresh_announced: false,
            last_cursor_sync: None,
            presented_luts: Vec::new(),
        })
    }

    /// Looks for the rates of an output that was off when this scheduler
    /// began, once its wake frame is on screen: TEST_ONLY needs it lit.
    /// Clients hear of the rates again.
    pub(super) fn discover_refresh(
        &mut self,
        drm: &DrmDevice,
        scanouts: &[Scanout],
        swapchains: &OutputSwapchains,
    ) {
        for pipeline in &self.pipelines {
            if pipeline.wake_modeset.is_some()
                || pipeline.wake_frame_pending
                || self.refresh_probed.contains(&pipeline.output_id)
            {
                continue;
            }
            self.refresh_probed.push(pipeline.output_id);
            let Some(scanout) = scanouts.get(pipeline.scanout_index) else {
                continue;
            };
            let Some(framebuffer) = swapchains
                .for_output(pipeline.output_id)
                .and_then(|pool| pool.buffers.get(pool.current))
                .map(|buffer| buffer.framebuffer())
            else {
                continue;
            };
            if let Some(switch) =
                RefreshSwitch::discover(drm, scanout, &pipeline.request, framebuffer)
            {
                self.refresh.push((pipeline.output_id, switch));
                self.refresh_announced = false;
            }
        }
    }

    /// Once per scheduler: the rates each output switches between without
    /// a modeset (mHz, the user's first), for clients to hear of.
    pub(super) fn take_refresh_announcement(&mut self) -> Option<Vec<(OutputId, Vec<u32>)>> {
        if std::mem::replace(&mut self.refresh_announced, true) {
            return None;
        }
        Some(
            self.refresh
                .iter()
                .map(|(output, switch)| (*output, switch.rates()))
                .collect(),
        )
    }

    /// Asks `output` for the held rate, else the rate that suits content at
    /// `frame_rate` mHz, else the user's rate. Whether that changed what it
    /// wants: the next flip carries the switch.
    pub(super) fn request_refresh(
        &mut self,
        output: OutputId,
        frame_rate: Option<u32>,
        hold: Option<u32>,
    ) -> bool {
        self.refresh
            .iter_mut()
            .find(|(id, _)| *id == output)
            .is_some_and(|(_, switch)| switch.request(frame_rate, hold))
    }

    /// Fence watches created lazily when an unwatched `IN_FENCE_FD` frame is
    /// discarded or rejected before KMS consumes its fence.
    pub(super) fn drain_ready_fence_watches(&mut self) -> std::vec::Drain<'_, ReadyFenceWatch> {
        self.pending_fence_watches.drain(..)
    }

    /// The outputs whose shown mode changed since the last call.
    pub(super) fn take_refresh_changes(&mut self) -> Vec<(OutputId, Mode)> {
        std::mem::take(&mut self.refresh_changes)
    }

    pub(super) fn publish_ready(
        &mut self,
        runtime: &FlutterRuntime,
        output: ReadyOutputFrame,
        metadata_revision: Option<u64>,
    ) -> Result<Option<ReadyFenceWatch>, Box<dyn Error>> {
        let fence_pool_index = self
            .ready_fences
            .iter()
            .position(|pool| pool.output_id == output.output_id)
            .ok_or("Flutter published a frame for an unknown output")?;
        let pool = &self.ready_fences[fence_pool_index];
        if output.configuration_generation == 0
            || output.configuration_generation != pool.configuration_generation
            || output.render_view_id != pool.render_view_id
            || !output
                .damage
                .matches_size(pool.size.width, pool.size.height)
            || pool
                .slots
                .get(output.index)
                .is_none_or(|slot| !slot.is_available())
            || output.request.tick.output != output.output_id
            || output.request.tick.presentation_target
                != output.request.tick.render_deadline + output.request.tick.interval
        {
            return Err("Flutter output metadata does not match its native pool".into());
        }
        if self
            .pipelines
            .iter()
            .find(|pipeline| pipeline.output_id == output.output_id)
            .is_some_and(|pipeline| !pipeline.frames.render_available())
        {
            return Err("cannot replace an unconsumed Flutter output frame".into());
        }

        let pipeline_index = self
            .pipelines
            .iter()
            .position(|pipeline| pipeline.output_id == output.output_id && !pipeline.powering_off);
        let token = next_ready_fence_token();
        // Composed frames targeting an active IN_FENCE_FD primary plane, and
        // direct+overlay frames whose overlay plane supports IN_FENCE_FD (when
        // the primary plane also supports IN_FENCE_FD or the client buffer is
        // already signaled), pass their GPU render fence directly to KMS
        // without waiting on the CPU. Skip the per-frame dup/epoll watch unless
        // audit or delivery trace needs GPU fence timing. If such a frame is
        // later discarded or rejected, a watch is installed lazily from the
        // stored fence.
        let can_pass_in_fence = pipeline_index.is_some_and(|index| {
            let pipeline = &self.pipelines[index];
            if pipeline.wake_modeset.is_some() {
                return false;
            }
            match &output.direct {
                None => pipeline.request.takes_in_fence(),
                Some(direct) => {
                    !direct.kept
                        && direct.overlay.is_some()
                        && pipeline.overlay_takes_in_fence
                        && (!direct.underlay_baked || pipeline.request.takes_in_fence())
                        && (pipeline.request.takes_in_fence()
                            || direct
                                .buffer
                                .guard
                                .as_ref()
                                .is_none_or(|guard| guard.pending_acquire().is_none()))
                }
            }
        });
        let skip_fence_watch =
            self.audit.is_none() && self.delivery_trace.is_none() && can_pass_in_fence;
        let watch = if skip_fence_watch {
            None
        } else {
            output
                .fence
                .as_ref()
                .map(|fence| fence.as_fd().try_clone_to_owned())
                .transpose()?
                .map(|fence| ReadyFenceWatch {
                    fence,
                    signal: ReadyFenceSignal {
                        output: output.output_id,
                        index: output.index,
                        token,
                    },
                })
        };

        runtime.publish_output(&output)?;
        let delivery = self
            .delivery_trace
            .as_mut()
            .map(|trace| trace.publish(token, &output));
        let ReadyOutputFrame {
            output_id,
            render_view_id: _,
            configuration_generation: _,
            index,
            fence,
            damage: _,
            capture_revision,
            rendered_at,
            raster_transaction: _,
            request,
            feedback,
            direct,
            retained_replay: _,
        } = output;
        if let Some(audit) = self.audit.as_mut() {
            let audit_index = fence_pool_index * self.audit_stride + index;
            audit.record_ready(
                audit_index,
                token,
                fence.is_some(),
                rendered_at,
                request.tick.render_deadline,
            );
        }

        let slot = &mut self.ready_fences[fence_pool_index].slots[index];
        slot.claim(fence, 1, token, watch.is_some())
            .expect("prevalidated Flutter fence slot changed during publication");
        if let Some(pipeline_index) = pipeline_index {
            let direct_bypass = match (&direct, metadata_revision) {
                (Some(direct), Some(revision)) => {
                    runtime.capture_direct_bypass_baseline(output_id, direct, revision)
                }
                _ => None,
            };
            let pipeline = &mut self.pipelines[pipeline_index];
            pipeline.direct_bypass = direct_bypass;
            // The surface a direct frame shows latches unsignaled from now on,
            // where the primary plane's flip can wait for its fence.
            pipeline.sync_latched(direct.as_ref());
            pipeline
                .frames
                .install_ready(OutputFrame {
                    delivery,
                    index,
                    owns_output_slot: true,
                    capture_revision,
                    request,
                    published_at: rendered_at.unwrap_or_else(Instant::now),
                    fence_signaled_at: slot.signaled.then(Instant::now),
                    submitted_at: Instant::now(),
                    in_fences_ready: false,
                    used_submit_lead: Duration::ZERO,
                    switched_mode: false,
                    wake_from_idle: false,
                    feedback,
                    direct: direct.map(|direct| DirectHold {
                        direct,
                        framebuffer: None,
                        colour: Vec::new(),
                        acquire_watched: false,
                    }),
                    render_fence: None,
                })
                .expect("prevalidated output Ready slot changed during publication");
        } else {
            if let Some(trace) = self.delivery_trace.as_mut() {
                trace.finish(delivery, DeliveryOutcome::UnpoweredOutput, None, None, None);
            }
            if slot.signaled {
                runtime.release_output(output_id, index)?;
                slot.release_user()?;
            } else {
                slot.discard_user_when_signaled()?;
            }
        }
        Ok(watch)
    }

    /// Returns the direct-scanout bypass contract for `output` when its
    /// pipeline is currently scanning out a compatible direct frame and no
    /// output in the scheduler is waking from DPMS.
    pub(super) fn direct_bypass_baseline(
        &self,
        output: OutputId,
        scanouts: &[Scanout],
        cursor: FrameCursor,
    ) -> Option<DirectBypassBaseline> {
        if self
            .pipelines
            .iter()
            .any(|pipeline| pipeline.wake_modeset.is_some() || pipeline.wake_frame_pending)
        {
            return None;
        }
        let has_pending_refresh = self
            .refresh
            .iter()
            .any(|(id, switch)| *id == output && switch.pending());
        let pipeline = self
            .pipelines
            .iter()
            .find(|pipeline| pipeline.output_id == output)?;
        let (baseline, _) =
            pipeline.direct_bypass_template(scanouts, cursor, has_pending_refresh)?;
        Some(baseline.clone())
    }

    /// Drops all cached direct-scanout bypass baselines (e.g. across output
    /// geometry or orientation transitions).
    pub(super) fn clear_direct_bypass_baselines(&mut self) {
        for pipeline in &mut self.pipelines {
            pipeline.direct_bypass = None;
        }
    }

    /// Returns true when `output`'s pipeline is currently scanning out a
    /// composed, inset-strip direct, or static hardware underlay frame with a
    /// render slot available (immediately or via fixed-refresh
    /// `DENIAL_RENDER_AHEAD` lookahead), unchanged cursor placement mode, and
    /// no pending wake modeset or refresh switch.
    pub(super) fn retained_replay_eligible(&self, output: OutputId, cursor: FrameCursor) -> bool {
        if self
            .pipelines
            .iter()
            .any(|pipeline| pipeline.wake_modeset.is_some() || pipeline.wake_frame_pending)
        {
            return false;
        }
        if self
            .refresh
            .iter()
            .any(|(id, switch)| *id == output && switch.pending())
        {
            return false;
        }
        self.pipelines
            .iter()
            .find(|pipeline| pipeline.output_id == output)
            .is_some_and(|pipeline| {
                pipeline_retained_replay_eligible(
                    pipeline.powering_off,
                    pipeline.frames.render_available(),
                    self.render_ahead,
                    pipeline.vrr,
                    pipeline
                        .scanning_direct
                        .as_ref()
                        .is_some_and(|hold| !direct_uses_retained_replay(&hold.direct)),
                    pipeline.frames.in_flight_since().is_some_and(|(frame, _)| {
                        frame
                            .direct
                            .as_ref()
                            .is_some_and(|hold| !direct_uses_retained_replay(&hold.direct))
                    }),
                    pipeline.frames.ready_blocks_retained_replay(),
                    pipeline.scanning_cursor == cursor,
                )
            })
    }

    /// Publishes a composed frame produced by Stagecraft's zero-Flutter
    /// retained scene replay path into `output`'s Ready slot (`owns_output_slot = true`).
    pub(super) fn publish_retained_replay(
        &mut self,
        runtime: &FlutterRuntime,
        output: ReadyOutputFrame,
        metadata_revision: Option<u64>,
    ) -> Result<Option<ReadyFenceWatch>, Box<dyn Error>> {
        let output_id = output.output_id;
        let watch = self.publish_ready(runtime, output, metadata_revision)?;
        if let Some(audit) = self.audit.as_mut() {
            audit.record_retained_replay();
        }
        self.retained_replay_frames = self.retained_replay_frames.saturating_add(1);
        if self.retained_replay_frames == 1 {
            info!(
                output = ?output_id,
                "stagecraft: zero-engine retained scene replay active"
            );
            self.retained_replay_report_at = Instant::now();
            self.retained_replay_reported = self.retained_replay_frames;
        } else {
            const RETAINED_REPLAY_REPORT_INTERVAL: Duration = Duration::from_secs(60);
            let now = Instant::now();
            if now.saturating_duration_since(self.retained_replay_report_at)
                >= RETAINED_REPLAY_REPORT_INTERVAL
            {
                let delta = self
                    .retained_replay_frames
                    .saturating_sub(self.retained_replay_reported);
                if delta > 0 {
                    info!(
                        output = ?output_id,
                        interval_retained_replay_frames = delta,
                        total_retained_replay_frames = self.retained_replay_frames,
                        "stagecraft: zero-engine retained scene replay summary"
                    );
                }
                self.retained_replay_report_at = now;
                self.retained_replay_reported = self.retained_replay_frames;
            }
        }
        Ok(watch)
    }

    /// Publishes a client DMA-BUF directly into `output`'s Ready slot without
    /// waking Flutter, claiming an `OutputBufferBroker` slot, or creating a
    /// render fence.
    pub(super) fn publish_direct_bypass(
        &mut self,
        request: OutputFrameRequest,
        candidate: DirectBypassCandidate,
        scanouts: &[Scanout],
    ) -> Result<(), Box<dyn Error>> {
        let output_id = request.tick.output;
        if request.tick.presentation_target
            != request.tick.render_deadline + request.tick.interval
        {
            return Err("direct-bypass request timeline metadata is inconsistent".into());
        }
        let has_pending_refresh = self
            .refresh
            .iter()
            .any(|(id, switch)| *id == output_id && switch.pending());
        let fence_pool_index = self
            .ready_fences
            .iter()
            .position(|pool| pool.output_id == output_id)
            .ok_or("direct-bypass output lost its native pool metadata")?;
        let configuration_generation = self.ready_fences[fence_pool_index].configuration_generation;
        let pipeline_index = self
            .pipelines
            .iter()
            .position(|pipeline| pipeline.output_id == output_id && !pipeline.powering_off)
            .ok_or("direct-bypass output pipeline is missing or powering off")?;
        let (texture_id, mut direct) = {
            let pipeline = &self.pipelines[pipeline_index];
            let (baseline, template) = pipeline
                .direct_bypass_template(scanouts, request.cursor, has_pending_refresh)
                .ok_or("direct-bypass pipeline became ineligible before publication")?;
            (baseline.texture_id, template.clone())
        };
        direct.buffer.dmabuf = candidate.dmabuf;
        direct.buffer.guard = Some(candidate.guard);
        direct.kept = direct.overlay.is_some();

        let scanning_index = self.pipelines[pipeline_index].scanning;
        let token = next_ready_fence_token();
        let delivery = self.delivery_trace.as_mut().map(|trace| {
            trace.publish_bypass(
                token,
                output_id,
                configuration_generation,
                scanning_index,
                request,
            )
        });
        if let Some(audit) = self.audit.as_mut() {
            let audit_index = fence_pool_index * self.audit_stride + scanning_index;
            audit.record_direct_bypass(audit_index, token, request.tick.render_deadline);
        }
        let feedback = candidate
            .feedback
            .filter(|token| token.pending())
            .into_iter()
            .collect();
        let kept = direct.kept;
        let pipeline = &mut self.pipelines[pipeline_index];
        pipeline.sync_latched(Some(&direct));
        pipeline
            .frames
            .install_ready(OutputFrame {
                delivery,
                index: scanning_index,
                owns_output_slot: false,
                capture_revision: 0,
                request,
                published_at: Instant::now(),
                fence_signaled_at: Some(Instant::now()),
                submitted_at: Instant::now(),
                in_fences_ready: false,
                used_submit_lead: Duration::ZERO,
                switched_mode: false,
                wake_from_idle: false,
                feedback,
                direct: Some(DirectHold {
                    direct,
                    framebuffer: None,
                    colour: Vec::new(),
                    acquire_watched: false,
                }),
                render_fence: None,
            })
            .expect("prevalidated output Ready slot changed during direct bypass publication");
        self.direct_bypass_frames = self.direct_bypass_frames.saturating_add(1);
        if self.direct_bypass_frames == 1 {
            info!(
                output = ?output_id,
                texture_id,
                kept,
                "planes: zero-engine direct-scanout bypass active"
            );
            self.direct_bypass_report_at = Instant::now();
            self.direct_bypass_reported = self.direct_bypass_frames;
        } else {
            const DIRECT_BYPASS_REPORT_INTERVAL: Duration = Duration::from_secs(60);
            let now = Instant::now();
            if now.saturating_duration_since(self.direct_bypass_report_at)
                >= DIRECT_BYPASS_REPORT_INTERVAL
            {
                let delta = self
                    .direct_bypass_frames
                    .saturating_sub(self.direct_bypass_reported);
                if delta > 0 {
                    info!(
                        output = ?output_id,
                        interval_direct_bypass_frames = delta,
                        total_direct_bypass_frames = self.direct_bypass_frames,
                        "planes: zero-engine direct-scanout bypass summary"
                    );
                }
                self.direct_bypass_report_at = now;
                self.direct_bypass_reported = self.direct_bypass_frames;
            }
        }
        Ok(())
    }

    pub(super) fn acknowledge_ready_fences(
        &mut self,
        runtime: &FlutterRuntime,
        signals: impl IntoIterator<Item = ReadyFenceSignal>,
    ) -> Result<(), Box<dyn Error>> {
        for signal in signals {
            // Wake-only watches (e.g. a client acquire fence on a plane without
            // IN_FENCE_FD) use token 0 purely to wake the loop for retry.
            if signal.token == 0 {
                continue;
            }
            let Some(pool_index) = self
                .ready_fences
                .iter()
                .position(|pool| pool.output_id == signal.output)
            else {
                continue;
            };
            let audit_index = pool_index * self.audit_stride + signal.index;
            if let Some(audit) = self.audit.as_mut() {
                audit.record_fence_signal(audit_index, signal.token);
            }
            if self.delivery_trace.is_some() {
                let now = Instant::now();
                for pipeline in &mut self.pipelines {
                    if pipeline.output_id != signal.output {
                        continue;
                    }
                    for delivery in [
                        pipeline.frames.ready.as_mut(),
                        pipeline
                            .frames
                            .in_flight
                            .as_mut()
                            .map(InFlightFrame::frame_mut),
                    ]
                    .into_iter()
                    .flatten()
                    .filter_map(|frame| frame.delivery.as_mut())
                    {
                        delivery.fence_signal(signal.token, now);
                    }
                }
            }
            if let Some(slot) = self.ready_fences[pool_index].slots.get_mut(signal.index) {
                let signaled = slot.mark_signaled(signal.token);
                if signaled {
                    let signaled_at = Instant::now();
                    for pipeline in &mut self.pipelines {
                        if pipeline.output_id == signal.output
                            && let Some(ready) = pipeline.frames.ready.as_mut()
                            && ready.index == signal.index
                        {
                            ready.fence_signaled_at = Some(signaled_at);
                        }
                    }
                    let discard_users = slot.discard_users_on_signal;
                    slot.discard_users_on_signal = 0;
                    for _ in 0..discard_users {
                        runtime.release_output(signal.output, signal.index)?;
                        slot.release_user()?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn acknowledge_volition_events(
        &mut self,
        drm: &DrmDevice,
        runtime: &mut FlutterRuntime,
        volition_events: impl IntoIterator<Item = volition::Event>,
        scanouts: &[Scanout],
        events: &mut RuntimeState,
    ) -> Result<Option<volition::Failure>, Box<dyn Error>> {
        let mut stalled = None;
        for event in volition_events {
            if !self.volition.owns(&event) {
                continue;
            }
            match event {
                volition::Event::Submitted {
                    commit,
                    submitted_at,
                    in_fences_ready,
                    ..
                } => {
                    let pipeline_index = self
                        .pipelines
                        .iter()
                        .position(|pipeline| pipeline.frames.scheduled_commit() == Some(commit))
                        .ok_or("Volition accepted a commit with no pending output frame")?;
                    let output_id = self.pipelines[pipeline_index].output_id;
                    let frame_index = self.pipelines[pipeline_index]
                        .frames
                        .acknowledge_submission(commit, submitted_at, in_fences_ready)?;
                    if let Some(frame) = self.pipelines[pipeline_index].frames.submitted() {
                        events.fingerprint.submitted(
                            output_id,
                            frame.request.fingerprint_epoch,
                            drm,
                        );
                    }
                    let audit_buffer_index = self
                        .ready_fences
                        .iter()
                        .position(|pool| pool.output_id == output_id)
                        .ok_or("submitted output lost its render-fence pool")?
                        * self.audit_stride
                        + frame_index;
                    let scanout = &scanouts[self.pipelines[pipeline_index].scanout_index];
                    events.pending.insert(scanout.output.crtc);
                    if let Some(audit) = self.audit.as_mut() {
                        audit.record_real_submission(
                            pipeline_index,
                            audit_buffer_index,
                            submitted_at,
                        );
                    }
                }
                volition::Event::CursorRejected(failure) => {
                    let id = failure.commit();
                    let p = self
                        .pipelines
                        .iter_mut()
                        .find(|p| p.frames.scheduled_commit() == Some(id))
                        .ok_or("rejected cursor commit has no scheduled frame")?;
                    let Some(InFlightFrame::Scheduled(mut scheduled)) = p.frames.in_flight.take()
                    else {
                        unreachable!("checked scheduled frame");
                    };
                    // A flip that carried a direct frame: the planes, not
                    // the cursor, are what the display refused.
                    let direct = if let Some(hold) = &scheduled.frame.direct {
                        warn!(%failure, "planes: the display refused a direct frame");
                        p.direct_bypass = None;
                        p.planes.forget_accepted(&hold.direct.buffer);
                        denial_stagecraft::plane_candidates::refuse(
                            &hold.direct.buffer,
                            "a direct flip was refused",
                        );
                        true
                    } else {
                        if let Some(c) = p.cursor.as_mut() {
                            c.submission_rejected(&failure);
                        }
                        false
                    };
                    let output_id = p.output_id;
                    let owns_output_slot = scheduled.frame.owns_output_slot;
                    let render_fence = scheduled.frame.render_fence.take();
                    drop(scheduled);
                    p.crtc_lut.in_flight = None;
                    if let Some((_, switch)) = self
                        .refresh
                        .iter_mut()
                        .find(|(output, _)| *output == output_id)
                    {
                        switch.dropped();
                    }
                    if let Some(fence) = render_fence {
                        // Retire asynchronously on fence readability instead of
                        // blocking the realtime compositor thread in poll().
                        let owned = match Arc::try_unwrap(fence) {
                            Ok(fd) => fd,
                            Err(arc) => arc.as_fd().try_clone_to_owned()?,
                        };
                        let pool_index = self
                            .ready_fences
                            .iter()
                            .position(|pool| pool.output_id == output_id)
                            .ok_or("rejected cursor commit lost its render-fence pool")?;
                        let slot = self.ready_fences[pool_index]
                            .slots
                            .get_mut(id.frame)
                            .ok_or("rejected cursor commit exceeds its render-fence pool")?;
                        let token = next_ready_fence_token();
                        slot.claim_pending_discard(token)?;
                        self.pending_fence_watches.push(ReadyFenceWatch {
                            fence: owned,
                            signal: ReadyFenceSignal {
                                output: output_id,
                                index: id.frame,
                                token,
                            },
                        });
                    } else if owns_output_slot {
                        runtime.release_output(output_id, id.frame)?;
                    }
                    if !direct {
                        runtime.select_cursor_planes(Vec::new());
                        self.last_cursor_sync = None;
                    }
                }
                volition::Event::Stalled(failure) => {
                    // Keep the pending frame and its Flutter ownership intact.
                    // The caller will invalidate this entire scheduler only
                    // after establishing a synchronous KMS baseline.
                    if stalled.is_none() {
                        stalled = Some(failure);
                    }
                }
                volition::Event::Failed(failure) => return Err(Box::new(failure)),
            }
        }
        Ok(stalled)
    }

    pub(super) fn submit_ready(
        &mut self,
        runtime: &FlutterRuntime,
        swapchains: &mut OutputSwapchains,
        scanout_allocator: &mut ScanoutAllocator,
        scanouts: &[Scanout],
        events: &mut RuntimeState,
    ) -> Result<(), Box<dyn Error>> {
        let audit_stride = self.audit_stride;
        let (
            pipelines,
            ready_fences,
            pending_fence_watches,
            presentation,
            audit,
            delivery_trace,
            refresh,
            refresh_changes,
        ) = (
            &mut self.pipelines,
            &mut self.ready_fences,
            &mut self.pending_fence_watches,
            &mut self.volition,
            &mut self.audit,
            &mut self.delivery_trace,
            &mut self.refresh,
            &mut self.refresh_changes,
        );
        let mut directly_submitted = Vec::new();
        // A capture reads the output buffer, and a wake commits it: frames
        // drawn meanwhile, and between a recording's captures, are composed
        // whole.
        plane_candidates::block(
            plane_candidates::Block::Output,
            events
                .wayland
                .as_ref()
                .is_some_and(|frontend| frontend.captures_hold_composition())
                || pipelines
                    .iter()
                    .any(|pipeline| pipeline.wake_modeset.is_some() || pipeline.wake_frame_pending),
        );
        for (pipeline_index, pipeline) in pipelines.iter_mut().enumerate() {
            if pipeline.powering_off || pipeline.frames.ready.is_none() {
                continue;
            }
            if let Some(InFlightFrame::Scheduled(scheduled)) = pipeline.frames.in_flight.as_ref() {
                let ready = pipeline
                    .frames
                    .ready
                    .as_ref()
                    .expect("checked ready output frame");
                let waking = pipeline.wake_modeset.is_some() || pipeline.wake_frame_pending;
                let strict_fp = events.fingerprint.strict_epoch_for(pipeline.output_id);
                if scheduled_supersedable(pipeline.vrr, waking, strict_fp, scheduled, ready) {
                    let old_commit = scheduled.commit;
                    let new_frame_index = ready.index;
                    let owns_output_slot = ready.owns_output_slot;
                    let fence_pool_index = ready_fences
                        .iter()
                        .position(|pool| pool.output_id == pipeline.output_id)
                        .ok_or("output pipeline lost its render-fence pool")?;
                    let mut gpu_ready = !owns_output_slot;
                    if owns_output_slot {
                        let ready_fence = ready_fences[fence_pool_index]
                            .slots
                            .get_mut(new_frame_index)
                            .ok_or("ready frame exceeds its output fence pool")?;
                        if !ready_fence.signaled
                            && ready_fence
                                .fence
                                .as_ref()
                                .is_some_and(|f| volition::sync_fence_signaled(f.as_fd()))
                        {
                            ready_fence.signaled = true;
                            if let Some(audit) = audit.as_mut() {
                                audit.record_fence_signal(
                                    fence_pool_index * audit_stride + new_frame_index,
                                    ready_fence.token,
                                );
                            }
                        }
                        if ready_fence.signaled {
                            gpu_ready = true;
                        } else if !ready_fence.watched
                            && let Some(fence) = ready_fence.fence.as_ref()
                        {
                            let cloned = fence.as_fd().try_clone_to_owned()?;
                            ready_fence.watched = true;
                            pending_fence_watches.push(ReadyFenceWatch {
                                fence: cloned,
                                signal: ReadyFenceSignal {
                                    output: pipeline.output_id,
                                    index: new_frame_index,
                                    token: ready_fence.token,
                                },
                            });
                        }
                    }
                    if gpu_ready {
                        let new_commit = CommitId {
                            stream: pipeline_index,
                            frame: new_frame_index,
                        };
                        let framebuffer = swapchains
                            .framebuffer(pipeline.output_id, new_frame_index)
                            .ok_or("ready frame exceeds its native output pool")?;
                        if presentation.replace_queued_framebuffer(
                            old_commit,
                            new_commit,
                            framebuffer,
                        ) {
                            let queued_at = ready.delivery.is_some().then(Instant::now);
                            let mut old_frame = pipeline
                                .frames
                                .supersede_scheduled_with_ready(new_commit, queued_at)?;
                            if owns_output_slot {
                                let ready_fence = ready_fences[fence_pool_index]
                                    .slots
                                    .get_mut(new_frame_index)
                                    .ok_or("ready frame exceeds its output fence pool")?;
                                ready_fence.release_user()?;
                            }
                            if let Some(trace) = delivery_trace.as_mut() {
                                trace.finish(
                                    old_frame.delivery.take(),
                                    DeliveryOutcome::ElapsedSuccessor,
                                    None,
                                    None,
                                    None,
                                );
                            }
                            if let Some(audit) = audit.as_mut() {
                                audit.stale_ready_drops =
                                    audit.stale_ready_drops.saturating_add(1);
                            }
                            let old_index = old_frame.index;
                            let old_owns_slot = old_frame.owns_output_slot;
                            let old_fence = old_frame.render_fence.take();
                            drop(old_frame);
                            if let Some(fence) = old_fence {
                                if volition::sync_fence_signaled(fence.as_fd()) {
                                    if old_owns_slot {
                                        runtime.release_output(pipeline.output_id, old_index)?;
                                    }
                                } else {
                                    let owned = match Arc::try_unwrap(fence) {
                                        Ok(fd) => fd,
                                        Err(arc) => arc.as_fd().try_clone_to_owned()?,
                                    };
                                    let slot = ready_fences[fence_pool_index]
                                        .slots
                                        .get_mut(old_index)
                                        .ok_or("superseded commit exceeds its render-fence pool")?;
                                    let token = next_ready_fence_token();
                                    slot.claim_pending_discard(token)?;
                                    pending_fence_watches.push(ReadyFenceWatch {
                                        fence: owned,
                                        signal: ReadyFenceSignal {
                                            output: pipeline.output_id,
                                            index: old_index,
                                            token,
                                        },
                                    });
                                }
                            } else if old_owns_slot {
                                runtime.release_output(pipeline.output_id, old_index)?;
                            }
                        }
                    }
                }
                continue;
            }
            if pipeline.frames.in_flight.is_some() {
                continue;
            }
            if let Some(hold) = pipeline
                .frames
                .ready
                .as_mut()
                .and_then(|frame| frame.direct.as_mut())
                && hold.framebuffer.is_none()
            {
                let scanout = &scanouts[pipeline.scanout_index];
                // A rebuilt or woken output's probe has not tried the overlay
                // yet when a frame drawn for the old one arrives.
                let probed = (0..hold.direct.overlay_count())
                    .all(|slot| scanout.overlays[slot].get().is_some());
                let imported = if probed {
                    pipeline
                        .planes
                        .primary_colour(scanout, &hold.direct.buffer)
                        .and_then(|colour| {
                            let fb = if hold.direct.underlay.is_some() {
                                swapchains
                                    .underlay_framebuffer(pipeline.output_id)
                                    .ok_or_else(|| {
                                        "missing hardware underlay framebuffer".to_owned()
                                    })
                            } else {
                                pipeline
                                    .planes
                                    .framebuffer(scanout, &hold.direct.buffer.dmabuf)
                            };
                            fb.map(|framebuffer| (framebuffer, colour))
                        })
                } else {
                    Err("no overlay plane was tried".to_owned())
                };
                match imported {
                    Ok((framebuffer, colour)) => {
                        hold.framebuffer = Some(framebuffer);
                        hold.colour = colour;
                    }
                    Err(error) => {
                        // Its output buffer holds only the region above the
                        // cover: show nothing of it. A buffer the planes
                        // refused composes from now on; one drawn before the
                        // probe composes until the probe accepts it again.
                        warn!(%error, "planes: cannot show a direct frame");
                        pipeline.direct_bypass = None;
                        let fence_pool_index = ready_fences
                            .iter()
                            .position(|pool| pool.output_id == pipeline.output_id)
                            .ok_or("output pipeline lost its render-fence pool")?;
                        if probed {
                            pipeline.planes.forget_accepted(&hold.direct.buffer);
                            plane_candidates::refuse(
                                &hold.direct.buffer,
                                "a direct frame could not be shown",
                            );
                        } else {
                            plane_candidates::forget(
                                ready_fences[fence_pool_index].render_view_id.get(),
                            );
                            pipeline.planes.probe_again();
                        }
                        let stale = pipeline
                            .frames
                            .take_ready()
                            .expect("checked direct output frame");
                        if let Some(trace) = delivery_trace.as_mut() {
                            trace.finish(
                                stale.delivery,
                                DeliveryOutcome::InvalidWakeOrFingerprint,
                                None,
                                None,
                                None,
                            );
                        }
                        discard_ready_frame(
                            runtime,
                            pipeline.output_id,
                            &mut ready_fences[fence_pool_index].slots,
                            stale,
                            pending_fence_watches,
                        )?;
                        continue;
                    }
                }
            }
            let frame = pipeline
                .frames
                .ready
                .as_ref()
                .expect("checked ready output frame");
            let frame_index = frame.index;
            let presentation_target = frame.request.tick.presentation_target;
            let fence_pool_index = ready_fences
                .iter()
                .position(|pool| pool.output_id == pipeline.output_id)
                .ok_or("output pipeline lost its render-fence pool")?;
            // A frame keeping the overlay needs that overlay on screen, as
            // the last commit left it; else its output buffer, never drawn,
            // shows nothing and the next frame draws the overlay again.
            let scanout_ref = &scanouts[pipeline.scanout_index];
            let overlay_slots_on = [
                scanout_ref.overlays[0]
                    .get()
                    .is_some_and(|overlay| overlay.on.get()),
                scanout_ref.overlays[1]
                    .get()
                    .is_some_and(|overlay| overlay.on.get()),
            ];
            let overlay_on = overlay_slots_on[0] || overlay_slots_on[1];
            let overlay_gone = frame.direct.as_ref().is_some_and(|hold| {
                if !hold.direct.kept {
                    return false;
                }
                let expected = hold.direct.overlay_count();
                let slots_match = (0..2).all(|slot| overlay_slots_on[slot] == (slot < expected));
                !(slots_match && pipeline.overlay_key == hold.direct.key)
            });
            if overlay_gone {
                debug!(
                    output = ?pipeline.output_id,
                    on = overlay_on,
                    "planes: a frame keeping the overlay finds it gone; discarded"
                );
                pipeline.direct_bypass = None;
                plane_candidates::overlay_lost(ready_fences[fence_pool_index].render_view_id.get());
            }
            if overlay_gone
                || frame.request.hardware_cursor()
                    != pipeline.cursor.as_ref().is_some_and(HardwareCursor::wanted)
                || (events.fingerprint.strict_epoch_for(pipeline.output_id)
                    && frame.request.fingerprint_epoch
                        != events.fingerprint.epoch_for(pipeline.output_id))
                || (pipeline.wake_frame_pending
                    && !events.fingerprint.exclusive_for(pipeline.output_id)
                    && !runtime.permits_wake_frame(frame.request.lock_frame_token))
                // A wake commits the output buffer, which a direct frame
                // drew only in part.
                || (pipeline.wake_modeset.is_some() && frame.direct.is_some())
            {
                let stale = pipeline
                    .frames
                    .take_ready()
                    .expect("checked wake frame disappeared");
                if let Some(trace) = delivery_trace.as_mut() {
                    trace.finish(
                        stale.delivery,
                        DeliveryOutcome::InvalidWakeOrFingerprint,
                        None,
                        None,
                        None,
                    );
                }
                discard_ready_frame(
                    runtime,
                    pipeline.output_id,
                    &mut ready_fences[fence_pool_index].slots,
                    stale,
                    pending_fence_watches,
                )?;
                continue;
            }
            // A panel waiting to wake the way the device is held keeps its
            // frame ready meanwhile.
            if events.wake_orientation.holds(Instant::now())
                && waits_for_orientation(pipeline, scanouts, events)
            {
                continue;
            }
            if let Some(scanout) = scanouts.get(pipeline.scanout_index)
                && let Some(pool_size) = swapchains
                    .for_output(pipeline.output_id)
                    .map(|pool| (pool.size.width, pool.size.height))
            {
                // The overlay's stand-in: the buffer it would show.
                let view = ready_fences[fence_pool_index].render_view_id;
                let shown = if plane_candidates::is_transparent(view.get()) {
                    swapchains.overlay_framebuffer(pipeline.output_id, pipeline.scanning)
                } else {
                    swapchains.framebuffer(pipeline.output_id, pipeline.scanning)
                };
                let output_id = pipeline.output_id;
                let scanning = pipeline.scanning;
                let underlay_fb = swapchains.underlay_framebuffer(output_id);
                let swapchains_cell = std::cell::RefCell::new(&mut *swapchains);
                let allocator_cell = std::cell::RefCell::new(&mut *scanout_allocator);
                pipeline.planes.check(
                    scanout,
                    view,
                    pool_size,
                    shown,
                    underlay_fb,
                    || {
                        let mut swapchains = swapchains_cell.borrow_mut();
                        let mut scanout_allocator = allocator_cell.borrow_mut();
                        let registered = {
                            let overlays = swapchains.ensure_overlays(
                                output_id,
                                &mut scanout_allocator,
                                &scanout.output.name,
                            )?;
                            runtime.register_output_overlays(output_id, view, &overlays)
                        };
                        registered
                            .then(|| swapchains.overlay_framebuffer(output_id, scanning))
                            .flatten()
                    },
                    || {
                        let mut swapchains = swapchains_cell.borrow_mut();
                        let mut scanout_allocator = allocator_cell.borrow_mut();
                        let registered = {
                            let underlay = swapchains.ensure_underlay(
                                output_id,
                                &mut scanout_allocator,
                                &scanout.output.name,
                            )?;
                            runtime.register_output_underlay(view, underlay)
                        };
                        registered
                            .then(|| swapchains.underlay_framebuffer(output_id))
                            .flatten()
                    },
                );
                pipeline.overlay_takes_in_fence = scanout.overlays_take_in_fence();
            }
            let scanout = &scanouts[pipeline.scanout_index];
            let owns_output_slot = frame.owns_output_slot;
            let ready_fence = ready_fences[fence_pool_index]
                .slots
                .get_mut(frame_index)
                .ok_or("ready frame exceeds its output fence pool")?;
            let can_pass_composed_in_fence = owns_output_slot
                && frame.direct.is_none()
                && pipeline.wake_modeset.is_none()
                && pipeline.request.takes_in_fence();
            let can_pass_overlay_in_fence = owns_output_slot
                && frame.direct.as_ref().is_some_and(|hold| {
                    let count = hold.direct.overlay_count();
                    let underlay_ok =
                        !hold.direct.underlay_baked || pipeline.request.takes_in_fence();
                    underlay_ok
                        && !hold.direct.kept
                        && count > 0
                        && pipeline.wake_modeset.is_none()
                        && (0..count).all(|slot| {
                            scanout.overlays[slot]
                                .get()
                                .is_some_and(|overlay| overlay.plane.takes_in_fence())
                        })
                });
            if owns_output_slot
                && !ready_fence.signaled
                && !can_pass_composed_in_fence
                && !can_pass_overlay_in_fence
            {
                // Without IN_FENCE_FD on the target plane (or for wake-modeset
                // paths), rendering must complete before crossing into KMS.
                continue;
            }
            // Never block the SCHED_RR main thread in wait_acquire() when a
            // direct frame's client buffer is still unsignaled on a primary
            // plane lacking IN_FENCE_FD: watch the acquire fence asynchronously
            // and retry once it signals.
            let pending_acquire_without_in_fence = (!pipeline.request.takes_in_fence())
                .then(|| {
                    frame
                        .direct
                        .as_ref()
                        .and_then(|hold| hold.direct.buffer.guard.as_ref())
                        .and_then(|guard| guard.pending_acquire().cloned())
                })
                .flatten();
            if let Some(fence) = pending_acquire_without_in_fence {
                if let Some(hold) = pipeline
                    .frames
                    .ready
                    .as_mut()
                    .and_then(|ready| ready.direct.as_mut())
                    && !hold.acquire_watched
                {
                    let owned = fence.as_fd().try_clone_to_owned()?;
                    hold.acquire_watched = true;
                    pending_fence_watches.push(ReadyFenceWatch {
                        fence: owned,
                        signal: ReadyFenceSignal {
                            output: pipeline.output_id,
                            index: frame_index,
                            token: 0,
                        },
                    });
                }
                continue;
            }
            let frame = pipeline
                .frames
                .ready
                .as_ref()
                .expect("checked ready output frame");
            let framebuffer = swapchains
                .framebuffer(pipeline.output_id, frame_index)
                .ok_or("ready frame exceeds its native output pool")?;
            let commit = CommitId {
                stream: pipeline_index,
                frame: frame_index,
            };

            // Niri's DPMS ordering is the important model here: clear the CRTC
            // on power-off, then render a new frame and let that frame perform
            // the enabling modeset. Never wake by restoring the parked frame.
            if let Some(wake) = pipeline.wake_modeset.as_ref() {
                let now = Instant::now();
                if now < wake.retry_at {
                    continue;
                }
                let scanout = scanouts
                    .get(pipeline.scanout_index)
                    .ok_or("DPMS wake pipeline references a missing scanout")?;
                let pool = swapchains
                    .for_output(pipeline.output_id)
                    .ok_or("DPMS wake output lost its native buffer pool")?;
                let state = output_plane_state(scanout, framebuffer, pool.size);
                let queued_at = frame.delivery.is_some().then(Instant::now);
                // Powering a panel up takes a quarter of a second or more,
                // which a blocking commit would spend in this thread.
                let transition = scanout.begin_power_on(&state).or_else(|reason| {
                    debug!(
                        output = scanout.output.name,
                        %reason,
                        "powering on the output with a blocking commit"
                    );
                    scanout
                        .surface
                        .test_state([state.clone()], true)
                        .and_then(|()| scanout.surface.commit([state], true))
                });
                if let Err(error) = transition {
                    let wake = pipeline
                        .wake_modeset
                        .as_mut()
                        .expect("checked DPMS wake modeset disappeared");
                    let disposition = wake.record_failure(now);
                    if disposition.first_failure {
                        warn!(
                            output = scanout.output.name,
                            %error,
                            retry_ms = DPMS_WAKE_RETRY_INTERVAL.as_millis(),
                            "fresh DPMS wake frame is waiting for KMS"
                        );
                    }
                    if disposition.recovery_required && !events.kms_presentation_recovery_requested
                    {
                        events.kms_presentation_recovery_requested = true;
                        warn!(
                            output = scanout.output.name,
                            failed_ms = DPMS_WAKE_RECOVERY_TIMEOUT.as_millis(),
                            "DPMS wake is requesting in-session KMS recovery"
                        );
                    }
                    continue;
                }

                let submitted_at = Instant::now();
                pipeline.frames.schedule_ready(
                    commit,
                    queued_at,
                    presentation_target,
                    None,
                    Duration::ZERO,
                    false,
                    !pipeline.vrr,
                )?;
                let submitted_frame = pipeline
                    .frames
                    .acknowledge_submission(commit, submitted_at, true)?;
                debug_assert_eq!(submitted_frame, frame_index);
                pipeline.wake_modeset = None;
                pipeline.latch_lead.reset();
                // The commit set the user's mode.
                if let Some(mode) = refresh
                    .iter_mut()
                    .find(|(id, _)| *id == pipeline.output_id)
                    .and_then(|(_, switch)| switch.reset())
                {
                    pipeline.blanking =
                        crate::presentation_clock::mode_timing(&mode).blanking_limit;
                    pipeline.update_vrr_hold_for_mode(&mode);
                    refresh_changes.push((pipeline.output_id, mode));
                }
                ready_fence.release_user()?;
                if ready_fence.users == 0 {
                    debug_assert!(ready_fence.fence.is_none());
                }
                events.pending.insert(scanout.output.crtc);
                if let Some(audit) = audit.as_mut() {
                    audit.record_real_submission(
                        pipeline_index,
                        fence_pool_index * audit_stride + frame_index,
                        submitted_at,
                    );
                }
                directly_submitted.push(pipeline.output_id);
                info!(
                    output = scanout.output.name,
                    framebuffer_index = frame_index,
                    "submitted fresh KMS frame to power on output"
                );
                continue;
            }

            let blanking = events
                .presentation_timings
                .get(&scanout.output.crtc)
                .map(|timing| timing.blanking_limit)
                .unwrap_or(pipeline.blanking);
            pipeline.blanking = blanking;
            let period = frame.request.tick.effective_interval;
            let submit_lead = pipeline.latch_lead.effective(blanking, period);
            let queued_at = frame.delivery.is_some().then(Instant::now);
            let hardware = frame.request.hardware_cursor();
            let direct = frame.direct.as_ref().map(DirectHold::commit);
            let base = match &direct {
                Some(direct) => {
                    pipeline
                        .request
                        .with_primary(direct.source, direct.crtc, direct.colour)
                }
                None => pipeline.request.clone(),
            };
            let mut request = pipeline
                .cursor
                .as_ref()
                .and_then(|cursor| cursor.update(hardware))
                .map(|cursor| base.with_cursor(cursor));
            let kept = direct.as_ref().is_some_and(|direct| direct.kept);
            // Composed frames pass their GPU render fence on the primary plane's
            // IN_FENCE_FD; direct+overlay frames pass it on the overlay plane's
            // IN_FENCE_FD so neither plane blocks the CPU before KMS submission.
            let mut took_ready_fence = false;
            let mut composed_render_fence = None;
            if owns_output_slot
                && !ready_fence.signaled
                && ready_fence.fence.is_some()
                && (can_pass_composed_in_fence || can_pass_overlay_in_fence)
            {
                let owned = if ready_fence.users == 1 {
                    took_ready_fence = true;
                    ready_fence.fence.take().expect("checked ready fence")
                } else {
                    ready_fence
                        .fence
                        .as_ref()
                        .expect("checked ready fence")
                        .as_fd()
                        .try_clone_to_owned()?
                };
                composed_render_fence = Some(Arc::new(owned));
            }
            let mut overlay_on_next = [None; 2];
            for slot in 0..2 {
                let commit_slot = match &direct {
                    Some(DirectCommit {
                        overlays,
                        transparent,
                        height,
                        kept: false,
                        ..
                    }) if overlays[slot].is_some() => {
                        let rect = overlays[slot].expect("checked");
                        let shown = transparent
                            .then(|| swapchains.overlay_framebuffer(pipeline.output_id, frame_index))
                            .flatten()
                            .unwrap_or(framebuffer);
                        let overlay_in_fence = can_pass_overlay_in_fence
                            .then(|| composed_render_fence.clone())
                            .flatten();
                        plane_probe::overlay_commit(
                            scanout,
                            slot,
                            Some((shown, plane_probe::memory_rect(rect, *height))),
                            overlay_in_fence,
                        )
                    }
                    // The overlay keeps the buffer it shows.
                    _ if kept => None,
                    _ if overlay_slots_on[slot] => {
                        plane_probe::overlay_commit(scanout, slot, None, None)
                    }
                    _ => None,
                };
                if let Some(ov) = commit_slot {
                    overlay_on_next[slot] = Some(ov.values[0] != 0);
                    request = Some(request.as_ref().unwrap_or(&base).with_cursor(ov));
                }
            }
            if direct.is_some() {
                // A refusal turns planes off instead of failing Denial.
                request = Some(request.unwrap_or_else(|| base.clone()).optional());
            }
            let key = direct.as_ref().and_then(|direct| direct.key);
            let switch = refresh
                .iter_mut()
                .find(|(id, _)| *id == pipeline.output_id)
                .map(|(_, switch)| switch);
            let switched = switch
                .as_ref()
                .and_then(|switch| switch.apply(request.as_ref().unwrap_or(&base)));
            let switching = switched.is_some();
            let submit_lead = if switching {
                request = switched;
                switch_submit_lead(period)
            } else {
                submit_lead
            };
            let lut = pipeline.crtc_lut.wanted.filter(|_| !switching);
            if let Some((property, blob)) = lut {
                request = Some(request.as_ref().unwrap_or(&base).with_crtc_property(
                    scanout.output.crtc.into(),
                    property,
                    blob,
                ));
            }
            // A cover latched before its producer finished it, or a composed
            // frame whose GPU fence has not signaled yet: pass the fence on the
            // primary plane's IN_FENCE_FD so KMS waits right up to hardware latch.
            if let Some(fence) = direct.as_ref().and_then(|direct| direct.acquire.clone()) {
                if base.takes_in_fence() {
                    request = Some(request.unwrap_or_else(|| base.clone()).with_in_fence(fence));
                }
            } else if (can_pass_composed_in_fence
                || (can_pass_overlay_in_fence
                    && direct.as_ref().is_some_and(|direct| direct.underlay_baked)))
                && let Some(fence) = composed_render_fence.as_ref()
            {
                request = Some(
                    request
                        .unwrap_or_else(|| base.clone())
                        .with_in_fence(Arc::clone(fence)),
                );
            }
            let schedule = resolve_submit_schedule(
                pipeline.vrr,
                switching,
                presentation_target,
                pipeline.last_presented_edge,
                period,
                submit_lead,
                Instant::now(),
            );
            let submission = presentation.submit_for_target_with_lead(
                commit,
                request.as_ref().unwrap_or(&base),
                direct.as_ref().map_or(framebuffer, |direct| direct.client),
                schedule.submit_target,
                schedule.submit_lead,
            );
            drop(request);
            let submission = match submission {
                Ok(submission) => submission,
                Err(error) => {
                    if took_ready_fence
                        && let Some(fence) = composed_render_fence.take()
                    {
                        ready_fence.fence = Arc::into_inner(fence);
                    }
                    return Err(error.into());
                }
            };
            if submission == Submission::Queued {
                if let Some(c) = pipeline.cursor.as_mut() {
                    c.scheduled(hardware);
                }
                if switching && let Some(switch) = switch {
                    switch.queued();
                }
                pipeline.crtc_lut.in_flight = lut.map(|(_, blob)| blob);
                let mut any_overlay_updated = false;
                let mut any_overlay_on = false;
                for (slot, next_on) in overlay_on_next.into_iter().enumerate() {
                    if let (Some(plane), Some(on)) = (scanout.overlays[slot].get(), next_on) {
                        plane.on.set(on);
                        any_overlay_updated = true;
                        any_overlay_on |= on;
                    }
                }
                if any_overlay_updated {
                    pipeline.overlay_key = key.filter(|_| any_overlay_on);
                } else if !kept {
                    pipeline.overlay_key = None;
                }
                pipeline.frames.schedule_ready(
                    commit,
                    queued_at,
                    schedule.submit_target,
                    composed_render_fence,
                    schedule.submit_lead,
                    switching,
                    schedule.wake_from_idle,
                )?;
                if owns_output_slot {
                    ready_fence.release_user()?;
                    if ready_fence.users == 0 {
                        debug_assert!(ready_fence.fence.is_none());
                    }
                }
            } else if took_ready_fence
                && let Some(fence) = composed_render_fence.take()
            {
                ready_fence.fence = Arc::into_inner(fence);
            }
        }
        if !directly_submitted.is_empty() {
            self.volition.note_modeset(true);
        }
        if let Some(frontend) = events.wayland.as_mut()
            && !directly_submitted.is_empty()
        {
            for output in directly_submitted {
                let announce = !events.ambient_display.refreshing(output)
                    && !events.fingerprint.exclusive_for(output);
                frontend.output_power_applied(output, true, announce);
            }
        }
        Ok(())
    }

    /// How long before a flip the commit for it enters KMS, on an output that
    /// shows a client's buffer on its primary plane and can pass that
    /// buffer's fence to KMS. Denial renders nothing of such a buffer, so the
    /// buffer makes a flip until that long before it. None while the output
    /// composes, and on a variable refresh output, which has no fixed flip.
    pub(super) fn direct_submit_lead(&self, tick: FrameTick) -> Option<Duration> {
        self.pipelines
            .iter()
            .find(|p| {
                p.output_id == tick.output
                    && !p.vrr
                    && p.latched.is_some()
                    && p.scanning_direct.is_some()
            })
            .map(|p| p.latch_lead.effective(p.blanking, tick.effective_interval))
    }

    pub(super) fn output_is_vrr(&self, output: OutputId) -> bool {
        self.pipelines
            .iter()
            .find(|pipeline| pipeline.output_id == output)
            .is_some_and(|pipeline| pipeline.vrr)
    }

    /// The per-output pipeline is the sole authority for successor production.
    /// An output may raster one following frame only while it has no completed
    /// successor waiting for Volition. A scheduled or submitted generation does
    /// not block raster: the third pool entry is reserved for that lookahead.
    /// Under `DENIAL_RENDER_AHEAD=1`, fixed-refresh outputs render ahead
    /// unconditionally; VRR outputs never do because their panel shows a late
    /// frame as soon as it arrives, so starting early would only add latency.
    pub(super) fn render_available(&self, output: OutputId) -> bool {
        self.pipelines.iter().any(|pipeline| {
            pipeline.output_id == output
                && !pipeline.powering_off
                && (pipeline.frames.render_available() || (self.render_ahead && !pipeline.vrr))
        })
    }

    /// Whether `output` must submit a KMS flip even if its composed scene
    /// reports empty frame damage (e.g. wake/modeset, cursor-mode transition,
    /// leaving direct scanout, or pending seamless refresh switch).
    pub(super) fn output_must_present(&self, output: OutputId, cursor: FrameCursor) -> bool {
        let Some(pipeline) = self
            .pipelines
            .iter()
            .find(|pipeline| pipeline.output_id == output)
        else {
            return true;
        };
        if pipeline.powering_off
            || pipeline.wake_modeset.is_some()
            || pipeline.wake_frame_pending
            || pipeline.scanning_direct.is_some()
            || pipeline.scanning_cursor != cursor
        {
            return true;
        }
        self.refresh
            .iter()
            .any(|(id, switch)| *id == output && switch.pending())
    }

    /// A frame already completed by Flutter must always be drained when an
    /// output disappeared or entered power-off, so its buffer can be released.
    /// Active outputs accept it only when their unique Ready slot is empty.
    pub(super) fn ready_handoff_available(&self, output: OutputId) -> bool {
        self.pipelines
            .iter()
            .find(|pipeline| pipeline.output_id == output)
            .is_none_or(|pipeline| pipeline.powering_off || pipeline.frames.render_available())
    }

    pub(super) fn retire_completions_for_shutdown(
        &mut self,
        runtime: &mut FlutterRuntime,
        swapchains: &mut OutputSwapchains,
        scanouts: &[Scanout],
        events: &mut RuntimeState,
    ) -> Result<(), Box<dyn Error>> {
        self.handle_completions(runtime, swapchains, scanouts, events, |_| None)
    }

    pub(super) fn handle_completions(
        &mut self,
        runtime: &mut FlutterRuntime,
        swapchains: &mut OutputSwapchains,
        scanouts: &[Scanout],
        events: &mut RuntimeState,
        next_tick: impl Fn(OutputId) -> Option<Instant>,
    ) -> Result<(), Box<dyn Error>> {
        self.presented_outputs.clear();
        if events.completed_page_flips.is_empty() {
            return Ok(());
        }
        let mut processing_error = None;
        let mut feedback_delivered = false;
        let mut modeset_ended = false;
        // Process only the completions present when this pass began. A
        // completion deferred behind Volition's independent Submitted queue
        // must remain queued for the next calloop dispatch instead of being
        // popped and retried forever in this pass.
        let queued_completions = events.completed_page_flips.len();
        for _ in 0..queued_completions {
            let completion = events
                .completed_page_flips
                .pop_front()
                .expect("counted page-flip completion disappeared");
            let Some(pipeline_index) = self.pipelines.iter().position(|pipeline| {
                scanouts[pipeline.scanout_index].output.crtc == completion.crtc
            }) else {
                continue;
            };
            let pipeline = &mut self.pipelines[pipeline_index];
            if let Some(took) = pipeline
                .kms_power_off
                .as_mut()
                .and_then(|power_off| power_off.completed(Instant::now()))
            {
                modeset_ended = true;
                info!(
                    output = scanouts[pipeline.scanout_index].output.name,
                    took_ms = took.as_millis(),
                    "KMS finished powering off the output"
                );
                continue;
            }
            let presented = match pipeline.frames.retire_completion() {
                CompletionRetirement::Retired(frame) => frame,
                CompletionRetirement::Deferred => {
                    self.volition_events.request_submitted_wake();
                    events.completed_page_flips.push_back(completion);
                    continue;
                }
                CompletionRetirement::Stale => continue,
            };
            events.pending.remove(&completion.crtc);
            let output_id = pipeline.output_id;
            if let Some(blob) = pipeline.crtc_lut.presented() {
                self.presented_luts.push((output_id, blob));
            }
            let mut switched_blanking = None;
            if let Some(mode) = self
                .refresh
                .iter_mut()
                .find(|(id, _)| *id == output_id)
                .and_then(|(_, switch)| switch.presented())
            {
                switched_blanking =
                    Some(crate::presentation_clock::mode_timing(&mode).blanking_limit);
                pipeline.update_vrr_hold_for_mode(&mode);
                self.refresh_changes.push((output_id, mode));
            }
            let previous = pipeline.scanning;
            if let Some(c) = pipeline.cursor.as_mut() {
                c.presented(presented.request.hardware_cursor());
            }
            let direct = presented.direct.is_some();
            if !direct {
                pipeline.direct_bypass = None;
            }
            if presented.owns_output_slot {
                // A frame that kept the overlay never showed its output buffer:
                // that goes back, and the overlay's stays on screen.
                let kept = presented
                    .direct
                    .as_ref()
                    .is_some_and(|hold| hold.direct.kept);
                let released = if kept { presented.index } else { previous };
                if !kept {
                    pipeline.scanning = presented.index;
                }
                // The previous direct frame's client buffer goes back now.
                pipeline.scanning_direct = presented.direct;
                pipeline.scanning_cursor = presented.request.cursor;
                pipeline.last_scanout_at = Instant::now();
                pipeline.vrr_retry_at = None;
                if let Err(error) = runtime.release_output(pipeline.output_id, released) {
                    processing_error = Some(error);
                    break;
                }
                if !kept {
                    swapchains.present(pipeline.output_id, presented.index)?;
                }
            } else {
                // A zero-engine bypassed direct frame never owned an output
                // buffer slot: keep `pipeline.scanning` (and any kept overlay
                // buffer) intact, and drop the previous direct frame's client
                // buffer now that KMS replaced it on the primary plane.
                pipeline.scanning_direct = presented.direct;
                pipeline.scanning_cursor = presented.request.cursor;
                pipeline.last_scanout_at = Instant::now();
                pipeline.vrr_retry_at = None;
            }
            // A direct frame's output buffer is not the screen: a capture
            // waits for the next composed frame (`plane_candidates::block`).
            if !direct && let Some(frontend) = events.wayland.as_mut() {
                frontend
                    .screencopy_output_presented(pipeline.output_id, presented.capture_revision);
            }
            if std::mem::take(&mut pipeline.wake_frame_pending) {
                modeset_ended = true;
                info!(
                    output = scanouts[pipeline.scanout_index].output.name,
                    took_ms = presented.submitted_at.elapsed().as_millis(),
                    "KMS finished powering on the output"
                );
            }

            // A missed edge can leave the already-rendered successor targeting
            // the edge which just completed. Submitting that generation now
            // would keep a one-frame-late stream permanently serialized, so
            // drop the unreachable off-screen successor when render-ahead is
            // off and the timeline has not yet consumed the replacement tick.
            // Otherwise keep the successor and present it late so the next
            // edge does not go blank.
            pipeline.blanking = switched_blanking
                .or_else(|| {
                    events
                        .presentation_timings
                        .get(&completion.crtc)
                        .map(|timing| timing.blanking_limit)
                })
                .unwrap_or(pipeline.blanking);
            if switched_blanking.is_some() {
                pipeline.latch_lead.reset();
            } else if !pipeline.vrr
                && !presented.switched_mode
                && !presented.wake_from_idle
                && completion.presented_at.is_some()
                && presented.in_fences_ready
                && presented.used_submit_lead > Duration::ZERO
            {
                let period = presented
                    .request
                    .tick
                    .effective_interval
                    .max(Duration::from_millis(1));
                // Do not let the first frame after an idle pause (whose phase
                // has not yet re-locked to the panel crystal) widen submit_lead.
                let from_idle = pipeline.last_presented_edge.is_none_or(|last| {
                    presented
                        .submitted_at
                        .saturating_duration_since(last)
                        > period * 4
                });
                if !from_idle {
                    let submit_to_pres = completion
                        .observed_at
                        .saturating_duration_since(presented.submitted_at);
                    let base_lead = kms_submit_lead(pipeline.blanking, period);
                    if let Some(new_lead) = pipeline.latch_lead.observe(
                        submit_to_pres,
                        period,
                        base_lead,
                        presented.used_submit_lead,
                    ) {
                        info!(
                            output = scanouts[pipeline.scanout_index].output.name,
                            submit_lead_us = new_lead.as_micros(),
                            base_lead_us = base_lead.as_micros(),
                            submit_to_pres_us = submit_to_pres.as_micros(),
                            period_us = period.as_micros(),
                            "output scheduler widened KMS submit lead after GPU-ready latch misses"
                        );
                    }
                }
            }
            pipeline.last_presented_edge = Some(completion.observed_at);
            match pipeline.frames.ready.as_ref().and_then(|ready| {
                ready_successor_replaceable(self.render_ahead, ready, completion.observed_at, || {
                    next_tick(output_id)
                })
            }) {
                Some(true) => {
                    let stale = pipeline
                        .frames
                        .take_ready()
                        .expect("checked elapsed output successor disappeared");
                    let fences = self
                        .ready_fences
                        .iter_mut()
                        .find(|pool| pool.output_id == pipeline.output_id)
                        .ok_or("elapsed output successor lost its render-fence pool")?;
                    if let Some(trace) = self.delivery_trace.as_mut() {
                        trace.finish(
                            stale.delivery,
                            DeliveryOutcome::ElapsedSuccessor,
                            None,
                            None,
                            None,
                        );
                    }
                    discard_ready_frame(
                        runtime,
                        pipeline.output_id,
                        &mut fences.slots,
                        stale,
                        &mut self.pending_fence_watches,
                    )?;
                    if let Some(audit) = self.audit.as_mut() {
                        audit.stale_ready_drops = audit.stale_ready_drops.saturating_add(1);
                    }
                }
                Some(false) => {
                    if let Some(audit) = self.audit.as_mut() {
                        audit.late_successors = audit.late_successors.saturating_add(1);
                    }
                }
                None => {}
            }

            // This is a real DRM completion matched to a submitted frame.
            // Some panels supply a zero timestamp: that disables clock training,
            // not the completion itself. Never substitute a frame callback.
            events
                .fingerprint
                .presented(pipeline.output_id, presented.request.fingerprint_epoch);
            let budget = (!presented.wake_from_idle
                && presented.used_submit_lead > Duration::ZERO
                && !pipeline.vrr)
                .then(|| {
                let period = presented.request.tick.effective_interval;
                let deadline = presented.request.tick.render_deadline;
                let cpu_work = presented.published_at.saturating_duration_since(deadline);
                let gpu_work = (!pipeline.request.takes_in_fence())
                    .then(|| {
                        presented
                            .fence_signaled_at
                            .map(|t| t.saturating_duration_since(deadline))
                    })
                    .flatten();
                let on_time = completion
                    .observed_at
                    .saturating_duration_since(presented.request.tick.presentation_target)
                    <= period / 4;
                crate::presentation_clock::PresentationBudget {
                    cpu_work,
                    gpu_work,
                    submit_lead: presented.used_submit_lead,
                    in_fences_ready: presented.in_fences_ready,
                    on_time,
                }
            });
            let presentation = PresentedOutput {
                id: scanouts[pipeline.scanout_index].output.id,
                logical_sequence: presented.request.tick.sequence,
                observed_at: completion.observed_at,
                presented_at: completion.presented_at,
                edge: completion.edge,
                sequence: completion.sequence,
                timeline_target: presented.request.tick.presentation_target,
                budget,
                wake_from_idle: presented.wake_from_idle,
            };
            if let Some(audit) = self.audit.as_mut() {
                let buffer_index = self
                    .ready_fences
                    .iter()
                    .position(|pool| pool.output_id == presentation.id)
                    .map(|pool| pool * self.audit_stride + presented.index);
                audit.record_presentation(
                    pipeline_index,
                    buffer_index,
                    completion.observed_at,
                    &presented.request.tick,
                    completion.sequence,
                    completion.presented_at.is_some(),
                    presented.wake_from_idle,
                );
            }
            feedback_delivered |= events
                .frontend_mut()
                .sampled_frame_presented(presentation, &presented.feedback);
            if let Some(trace) = self.delivery_trace.as_mut() {
                trace.finish(
                    presented.delivery,
                    DeliveryOutcome::Presented,
                    Some(completion.observed_at),
                    completion.presented_at,
                    completion.sequence,
                );
            }
            self.presented_outputs.push(presentation);
            self.presented_frames = self.presented_frames.saturating_add(1);
        }
        if modeset_ended {
            self.volition.note_modeset(self.modeset_in_flight());
        }
        if feedback_delivered {
            events.frontend_mut().display_handle.flush_clients()?;
        }
        events
            .frontend_mut()
            .outputs_presented(&self.presented_outputs)?;
        if let Some(error) = processing_error {
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn process_screencopies_at_tick(
        &self,
        tick: FrameTick,
        renderer: &mut GlesRenderer,
        runtime: &FlutterRuntime,
        swapchains: &OutputSwapchains,
        scanouts: &[Scanout],
        events: &mut RuntimeState,
    ) -> Result<(), Box<dyn Error>> {
        let Some(buffer_index) = self.framebuffer_index_for_output(tick.output, scanouts) else {
            return Ok(());
        };
        // A direct frame's output buffer is not what the screen shows: the
        // capture waits for the next composed frame, which it asks for
        // (`plane_candidates::block`).
        if self
            .pipelines
            .iter()
            .any(|pipeline| pipeline.output_id == tick.output && pipeline.scanning_direct.is_some())
        {
            return Ok(());
        }
        let Some(frontend) = events.wayland.as_mut() else {
            return Ok(());
        };
        if !frontend.has_pending_screencopy_for_output(tick.output) {
            return Ok(());
        }
        let Some(cursor) = self.scanning_cursor(tick.output, scanouts) else {
            return Ok(());
        };
        let timestamp = frontend.screencopy_clock_now();
        let buffer = swapchains
            .for_output(tick.output)
            .and_then(|pool| pool.buffers.get(buffer_index))
            .ok_or("screencopy output buffer exceeds its native pool")?;
        frontend.process_screencopies(
            renderer,
            buffer.scene_dmabuf(),
            tick.output,
            cursor,
            timestamp,
            || runtime.retain_output(tick.output, buffer_index),
        )
    }

    pub(super) fn framebuffer_index_for_output(
        &self,
        output: OutputId,
        scanouts: &[Scanout],
    ) -> Option<usize> {
        self.pipelines
            .iter()
            .find(|pipeline| {
                !pipeline.powering_off && scanouts[pipeline.scanout_index].output.id == output
            })
            .map(|pipeline| pipeline.scanning)
    }

    /// Where the frame on `output`'s screen shows the cursor; none while the
    /// output is off.
    pub(super) fn scanning_cursor(
        &self,
        output: OutputId,
        scanouts: &[Scanout],
    ) -> Option<FrameCursor> {
        self.pipelines
            .iter()
            .find(|pipeline| {
                !pipeline.powering_off && scanouts[pipeline.scanout_index].output.id == output
            })
            .map(|pipeline| pipeline.scanning_cursor)
    }

    pub(super) fn has_submitted(&self) -> bool {
        self.pipelines
            .iter()
            .any(|pipeline| pipeline.frames.submitted().is_some())
    }

    /// Reports a commit which entered Volition or KMS but produced no
    /// page-flip event. The compositor can then drop every DRM/render fd and
    /// let its supervisor start a fresh graphics stack instead of displaying
    /// one frozen frame.
    pub(super) fn presentation_stall(&self, now: Instant) -> Option<PresentationStall> {
        let timeout = presentation_stall_timeout(self.modeset_in_flight());
        self.pipelines.iter().find_map(|pipeline| {
            let (frame, since) = pipeline.frames.in_flight_since()?;
            let elapsed = presentation_stall_age(since, now, timeout)?;
            Some(PresentationStall {
                scanout_index: pipeline.scanout_index,
                framebuffer_index: frame.index,
                pending_frames: 1,
                elapsed,
            })
        })
    }

    /// Ensures calloop wakes when the oldest scheduled or accepted commit
    /// reaches the watchdog deadline even if Volition or the kernel never
    /// reports progress.
    pub(super) fn limit_presentation_watchdog_timeout(
        &self,
        now: Instant,
        timeout: Duration,
    ) -> Duration {
        let stall = presentation_stall_timeout(self.modeset_in_flight());
        self.pipelines
            .iter()
            .filter_map(|pipeline| match pipeline.kms_power_off {
                Some(KmsPowerOff::InFlight(since)) => Some(since),
                _ => pipeline.frames.in_flight_since().map(|(_, since)| since),
            })
            .map(|since| presentation_watchdog_remaining(since, now, stall))
            .fold(timeout, Duration::min)
    }

    /// Whether KMS is powering an output up or down. A blocking commit would
    /// wait for it then.
    pub(super) fn modeset_in_flight(&self) -> bool {
        self.pipelines.iter().any(OutputPipeline::modeset_in_flight)
    }

    pub(super) fn shutdown_volition(&mut self) {
        self.volition.shutdown();
    }

    pub(super) fn has_pending_scanout_work(&self) -> bool {
        self.pipelines
            .iter()
            .any(|pipeline| pipeline.frames.has_work() || pipeline.kms_power_off.is_some())
    }

    pub(super) fn begin_power_off(
        &mut self,
        runtime: &FlutterRuntime,
        output: OutputId,
        scanouts: &[Scanout],
    ) -> Result<bool, Box<dyn Error>> {
        let Some(pipeline) = self
            .pipelines
            .iter_mut()
            .find(|pipeline| scanouts[pipeline.scanout_index].output.id == output)
        else {
            return Ok(false);
        };
        pipeline.powering_off = true;
        pipeline.direct_bypass = None;
        self.last_cursor_sync = None;
        if let Some(ready) = pipeline.frames.take_ready() {
            let fences = self
                .ready_fences
                .iter_mut()
                .find(|pool| pool.output_id == output)
                .ok_or("power-off output lost its render-fence pool")?;
            if let Some(trace) = self.delivery_trace.as_mut() {
                trace.finish(ready.delivery, DeliveryOutcome::PowerOff, None, None, None);
            }
            discard_ready_frame(
                runtime,
                output,
                &mut fences.slots,
                ready,
                &mut self.pending_fence_watches,
            )?;
        }
        let submitted = pipeline.frames.in_flight.is_some();
        Ok(submitted)
    }

    /// Turns `output` off in KMS, once `begin_power_off` found it idle. The
    /// panel takes a quarter of a second or more, so the commit does not wait
    /// for it; `powered_off_output` names the output once it is dark.
    pub(super) fn submit_power_off(
        &mut self,
        output: OutputId,
        scanouts: &[Scanout],
    ) -> Result<(), DrmError> {
        let Some(pipeline) = self
            .pipelines
            .iter_mut()
            .find(|pipeline| pipeline.output_id == output)
        else {
            return Ok(());
        };
        let scanout = &scanouts[pipeline.scanout_index];
        pipeline.kms_power_off = Some(if pipeline.wake_modeset.is_some() {
            // The frame that was to light it never reached KMS.
            KmsPowerOff::Dark
        } else {
            let cursor = pipeline.cursor.as_ref().map(HardwareCursor::plane);
            match scanout.begin_power_off(cursor) {
                Ok(()) => KmsPowerOff::InFlight(Instant::now()),
                Err(reason) => {
                    debug!(
                        output = scanout.output.name,
                        %reason,
                        "powering off the output with a blocking commit"
                    );
                    scanout.power_off()?;
                    KmsPowerOff::Dark
                }
            }
        });
        self.volition.note_modeset(self.modeset_in_flight());
        Ok(())
    }

    /// Whether an output's panel is on its way up or down, or dark and still
    /// to be taken by `powered_off_output`. Whatever decides about display
    /// power waits meanwhile: it only ever meets outputs that are lit or dark.
    pub(super) fn switching_power(&self) -> bool {
        self.modeset_in_flight()
            || self
                .pipelines
                .iter()
                .any(|pipeline| pipeline.kms_power_off.is_some())
    }

    /// An output KMS turned off, for the caller to hand to `power_off`.
    pub(super) fn powered_off_output(&self, now: Instant) -> Option<OutputId> {
        self.pipelines
            .iter()
            .find(|pipeline| pipeline.kms_power_off.is_some_and(|off| off.over(now)))
            .map(|pipeline| pipeline.output_id)
    }

    pub(super) fn cancel_power_off(&mut self, output: OutputId, scanouts: &[Scanout]) {
        if let Some(pipeline) = self
            .pipelines
            .iter_mut()
            .find(|pipeline| scanouts[pipeline.scanout_index].output.id == output)
        {
            pipeline.powering_off = false;
            self.last_cursor_sync = None;
        }
    }

    pub(super) fn power_on_pending(&self, output: OutputId) -> bool {
        self.pipelines
            .iter()
            .find(|pipeline| pipeline.output_id == output)
            .is_some_and(|pipeline| pipeline.wake_modeset.is_some())
    }

    /// The output is on and has shown a frame since it woke.
    pub(super) fn shows_frames(&self, output: OutputId) -> bool {
        self.pipelines
            .iter()
            .any(|pipeline| pipeline.output_id == output && !pipeline.wake_frame_pending)
    }

    /// Drops the wake frames the orientation holds, drawn the old way up,
    /// and names their outputs.
    pub(super) fn discard_wake_frames(
        &mut self,
        runtime: &FlutterRuntime,
        scanouts: &[Scanout],
        events: &RuntimeState,
    ) -> Result<Vec<OutputId>, Box<dyn Error>> {
        let mut discarded = Vec::new();
        for pipeline in &mut self.pipelines {
            if !waits_for_orientation(pipeline, scanouts, events)
                || pipeline.frames.in_flight.is_some()
            {
                continue;
            }
            let Some(held) = pipeline.frames.take_ready() else {
                continue;
            };
            let fences = self
                .ready_fences
                .iter_mut()
                .find(|pool| pool.output_id == pipeline.output_id)
                .ok_or("waking output lost its render-fence pool")?;
            if let Some(trace) = self.delivery_trace.as_mut() {
                trace.finish(
                    held.delivery,
                    DeliveryOutcome::InvalidWakeOrFingerprint,
                    None,
                    None,
                    None,
                );
            }
            discard_ready_frame(
                runtime,
                pipeline.output_id,
                &mut fences.slots,
                held,
                &mut self.pending_fence_watches,
            )?;
            discarded.push(pipeline.output_id);
        }
        Ok(discarded)
    }

    pub(super) fn ready_for_unlock(&self, output: OutputId) -> bool {
        self.pipelines.iter().any(|pipeline| {
            pipeline.output_id == output && !pipeline.powering_off && !pipeline.wake_frame_pending
        })
    }

    pub(super) fn power_off(
        &mut self,
        runtime: &FlutterRuntime,
        output: OutputId,
        scanouts: &[Scanout],
    ) -> Result<(), Box<dyn Error>> {
        let Some(index) = self
            .pipelines
            .iter()
            .position(|pipeline| scanouts[pipeline.scanout_index].output.id == output)
        else {
            return Ok(());
        };
        if self.pipelines[index].frames.in_flight.is_some() {
            return Err("cannot power off an output with pending scanout work".into());
        }

        let mut pipeline = self.pipelines.remove(index);
        if matches!(pipeline.kms_power_off, Some(KmsPowerOff::InFlight(_))) {
            warn!(
                output = scanouts[pipeline.scanout_index].output.name,
                "KMS never said that the output it powered off is dark"
            );
            self.volition.note_modeset(self.modeset_in_flight());
        }
        if let Some(ready) = pipeline.frames.take_ready() {
            let fences = self
                .ready_fences
                .iter_mut()
                .find(|pool| pool.output_id == output)
                .ok_or("power-off output lost its render-fence pool")?;
            if let Some(trace) = self.delivery_trace.as_mut() {
                trace.finish(ready.delivery, DeliveryOutcome::PowerOff, None, None, None);
            }
            discard_ready_frame(
                runtime,
                output,
                &mut fences.slots,
                ready,
                &mut self.pending_fence_watches,
            )?;
        }
        self.parked.push((output, pipeline.scanning));
        self.last_cursor_sync = None;
        Ok(())
    }

    /// Shows `blob` in output `output`'s `GAMMA_LUT` with its next flips.
    /// False when the output presents nothing to carry it.
    pub(super) fn queue_crtc_lut(
        &mut self,
        output: OutputId,
        property: smithay::reexports::drm::control::property::Handle,
        blob: u64,
    ) -> bool {
        let Some(pipeline) = self
            .pipelines
            .iter_mut()
            .find(|pipeline| pipeline.output_id == output && !pipeline.powering_off)
        else {
            return false;
        };
        pipeline.crtc_lut.wanted = Some((property, blob));
        true
    }

    /// The LUT blobs flips showed since the last call, per output.
    pub(super) fn take_presented_luts(&mut self) -> Vec<(OutputId, u64)> {
        std::mem::take(&mut self.presented_luts)
    }

    /// Whether output `output`'s flips still carry a LUT to the screen.
    pub(super) fn crtc_lut_pending(&self, output: OutputId) -> bool {
        self.pipelines
            .iter()
            .any(|pipeline| pipeline.output_id == output && pipeline.crtc_lut.wanted.is_some())
    }

    /// The LUT went in by other means: the flips stop carrying one.
    pub(super) fn clear_crtc_lut(&mut self, output: OutputId) {
        for pipeline in self
            .pipelines
            .iter_mut()
            .filter(|pipeline| pipeline.output_id == output)
        {
            pipeline.crtc_lut = CrtcLut::default();
        }
    }

    /// Outputs that are on, whose frames a capture can wait for.
    pub(super) fn screen_outputs(&self) -> impl Iterator<Item = OutputId> + '_ {
        self.pipelines
            .iter()
            .filter(|pipeline| !pipeline.powering_off)
            .map(|pipeline| pipeline.output_id)
    }

    /// Whether every output that is on shows a frame a capture that does or
    /// does not want the cursor can take as it is.
    pub(super) fn screens_serve(&self, wants_cursor: bool) -> bool {
        self.pipelines
            .iter()
            .filter(|pipeline| !pipeline.powering_off)
            // A direct frame's output buffer is not what the screen shows.
            .all(|pipeline| {
                pipeline.scanning_cursor.serves(wants_cursor) && pipeline.scanning_direct.is_none()
            })
    }

    /// Whether `output` rests on a direct frame: its screen shows a client's
    /// buffer, which no capture can read, and nothing newer is on its way.
    pub(super) fn rests_on_direct_frame(&self, output: OutputId) -> bool {
        self.pipelines.iter().any(|pipeline| {
            pipeline.output_id == output
                && !pipeline.powering_off
                && pipeline.scanning_direct.is_some()
                && !pipeline.frames.has_work()
        })
    }

    /// How far `output` is with its frames, `drawing` while the renderer
    /// draws one. An output that is off has none.
    pub(super) fn output_frames(&self, output: OutputId, drawing: bool) -> OutputFrames {
        let pipeline = self
            .pipelines
            .iter()
            .find(|pipeline| pipeline.output_id == output);
        OutputFrames {
            drawing,
            queued: pipeline.is_some_and(|pipeline| pipeline.frames.has_work()),
            direct: pipeline.is_some_and(|pipeline| {
                !pipeline.powering_off
                    && pipeline
                        .frames
                        .newest()
                        .map_or(&pipeline.scanning_direct, |frame| &frame.direct)
                        .is_some()
            }),
        }
    }

    pub(super) fn stable_framebuffer_index(&self, output: OutputId) -> Option<usize> {
        self.pipelines
            .iter()
            .find(|pipeline| pipeline.output_id == output)
            .map(|pipeline| pipeline.scanning)
            .or_else(|| {
                self.parked
                    .iter()
                    .find_map(|(candidate, index)| (*candidate == output).then_some(*index))
            })
    }

    pub(super) fn power_on(
        &mut self,
        runtime: &FlutterRuntime,
        scanout_index: usize,
        framebuffer_index: usize,
        scanouts: &[Scanout],
        swapchains: &OutputSwapchains,
    ) -> Result<(), Box<dyn Error>> {
        let output = scanouts
            .get(scanout_index)
            .ok_or("DPMS wake references a missing scanout")?;
        if self
            .pipelines
            .iter()
            .any(|pipeline| pipeline.scanout_index == scanout_index)
        {
            return Ok(());
        }

        let parked = self
            .parked
            .iter()
            .position(|(candidate, index)| {
                *candidate == output.output.id && *index == framebuffer_index
            })
            .ok_or("DPMS wake disagrees with the parked output buffer")?;
        self.parked.swap_remove(parked);
        let pool = swapchains
            .for_output(output.output.id)
            .ok_or("DPMS wake output has no native framebuffer pool")?;
        if pool.current != framebuffer_index {
            return Err("DPMS wake pool disagrees with scheduler scanout".into());
        }
        plane_candidates::allow_overlay(
            pool.render_view_id.get(),
            !is_amdgpu(output.surface.device_fd()),
        );
        let (vrr_min_hz, vrr_hold) = vrr_hold_config(output);
        self.pipelines.push(OutputPipeline {
            cursor: HardwareCursor::discover(output),
            planes: PlaneProbe::new(output),
            output_id: output.output.id,
            scanout_index,
            scanning: framebuffer_index,
            scanning_direct: None,
            direct_bypass: None,
            latched: None,
            overlay_key: None,
            overlay_takes_in_fence: output.overlays_take_in_fence(),
            scanning_cursor: FrameCursor::Absent,
            frames: OutputPipelineFrames::default(),
            powering_off: false,
            kms_power_off: None,
            wake_modeset: Some(WakeModeset::new(Instant::now())),
            wake_frame_pending: true,
            request: plane_commit(output, pool.size)?,
            blanking: crate::presentation_clock::mode_timing(&output.shown_mode()).blanking_limit,
            latch_lead: AdaptiveSubmitLead::default(),
            last_presented_edge: None,
            vrr: output.output.vrr_enabled,
            vrr_min_hz,
            vrr_hold,
            vrr_retry_at: None,
            last_scanout_at: Instant::now(),
            crtc_lut: CrtcLut::default(),
        });
        self.last_cursor_sync = None;
        let _ = runtime;
        Ok(())
    }

    /// Establishes an idle ownership boundary before replacing render pools
    /// or their Flutter runtime. Each output keeps its own current native
    /// framebuffer; the topology transaction snapshots those exact states for
    /// rollback instead of forcing all outputs through a convergence frame.
    pub(super) fn prepare_reconfiguration(
        &mut self,
        scanouts: &[Scanout],
        events: &mut RuntimeState,
    ) -> Result<(), Box<dyn Error>> {
        if self.has_pending_scanout_work() {
            return Err("cannot converge outputs while a frame is ready or submitted".into());
        }
        if self.pipelines.len() != scanouts.iter().filter(|scanout| scanout.powered).count() {
            return Err("output scheduler topology no longer matches KMS scanouts".into());
        }

        if self.pipelines.is_empty() {
            events.pending.clear();
            events.completed_page_flips.clear();
            return Ok(());
        }
        events.pending.clear();
        events.completed_page_flips.clear();
        Ok(())
    }

    pub(super) fn delivery_trace_snapshot(&self) -> serde_json::Value {
        let Some(trace) = self.delivery_trace.as_ref() else {
            return serde_json::json!({"enabled": false});
        };
        trace.snapshot(self.pipelines.iter().flat_map(|pipeline| {
            let in_flight = pipeline
                .frames
                .in_flight
                .as_ref()
                .and_then(|in_flight| in_flight.frame().delivery.as_ref());
            pipeline
                .frames
                .ready
                .as_ref()
                .and_then(|frame| frame.delivery.as_ref())
                .into_iter()
                .chain(in_flight)
        }))
    }

    pub(super) fn presented_frames(&self) -> u64 {
        self.presented_frames
    }

    pub(super) fn direct_bypass_frames(&self) -> u64 {
        self.direct_bypass_frames
    }

    pub(super) fn retained_replay_frames(&self) -> u64 {
        self.retained_replay_frames
    }

    pub(super) fn presented_outputs(&self) -> &[PresentedOutput] {
        &self.presented_outputs
    }
}

#[cfg(test)]
mod feedback_audit_tests {
    use super::*;

    fn tick(render_deadline: Instant, presentation_target: Instant) -> FrameTick {
        FrameTick {
            output: OutputId(1),
            sequence: 1,
            nominal_interval: Duration::from_millis(4),
            effective_interval: Duration::from_millis(4),
            interval: Duration::from_millis(4),
            render_deadline,
            presentation_target,
        }
    }

    #[test]
    fn estimated_completions_do_not_create_physical_latency_or_bridge_sequences() {
        let now = Instant::now();
        let mut audit = OutputSchedulerAudit::new(3, vec![OutputId(1)]);
        audit.submitted_at[0] = Some(now - Duration::from_millis(2));
        audit.record_presentation(
            0,
            None,
            now,
            &tick(now - Duration::from_millis(5), now),
            Some(42),
            true,
            false,
        );
        assert_eq!(audit.physical_presentations, 1);
        assert_eq!(audit.submit_to_presentation.samples, 1);
        audit.submitted_at[0] = Some(now);
        audit.record_presentation(0, None, now, &tick(now, now), None, false, false);
        assert_eq!(audit.estimated_presentations, 1);
        assert_eq!(audit.physical_presentations, 1);
        assert_eq!(audit.submit_to_presentation.samples, 1);
        assert_eq!(audit.presentation_interval.samples, 0);
        assert_eq!(audit.last_presented_at[0], None);
        assert_eq!(audit.last_sequences[0], None);
        assert_eq!(audit.submitted_at[0], None);
        audit.record_presentation(
            0,
            None,
            now + Duration::from_millis(8),
            &tick(now, now),
            Some(1000),
            true,
            false,
        );
        assert_eq!(audit.sequence_samples, 0);
        // Two refreshes after its own target, not a gap bridged from the
        // sequence before the estimate.
        assert_eq!(audit.missed_vblanks, 2);
        assert_eq!(audit.presentation_interval.samples, 0);
        assert_eq!(audit.completion_interval.samples, 2);
    }

    #[test]
    fn idle_refreshes_between_frames_are_not_missed() {
        let start = Instant::now();
        let mut audit = OutputSchedulerAudit::new(3, vec![OutputId(1)]);
        audit.record_presentation(0, None, start, &tick(start, start), Some(10), true, false);
        // Two seconds of a still screen at 4 ms, then a frame on its target.
        let later = start + Duration::from_secs(2);
        audit.record_presentation(0, None, later, &tick(later, later), Some(510), true, false);
        assert_eq!(audit.sequence_delta_max, 500);
        assert_eq!(audit.missed_vblanks, 0);
        // A frame two refreshes after its target missed two.
        let target = later + Duration::from_millis(4);
        audit.record_presentation(
            0,
            None,
            target + Duration::from_millis(8),
            &tick(target, target),
            Some(513),
            true,
            false,
        );
        assert_eq!(audit.missed_vblanks, 2);
        assert_eq!(audit.missed_vblanks_by_output[0], 2);
    }

    #[test]
    fn a_late_frame_names_the_stage_that_ran_over() {
        let target = Instant::now() + Duration::from_millis(10);
        let deadline = target - Duration::from_millis(2);
        let mut audit = OutputSchedulerAudit::new(3, vec![OutputId(1)]);

        // On time: no record.
        audit.record_presentation(
            0,
            Some(1),
            target,
            &tick(deadline, target),
            Some(1),
            true,
            false,
        );
        assert_eq!(audit.late_frames_by_output[0], 0);

        // Flutter handed the frame over after its render deadline.
        audit.ready_published_at[1] = Some(deadline + Duration::from_millis(1));
        audit.fence_signaled_at[1] = Some(deadline + Duration::from_millis(1));
        audit.submitted_at[0] = Some(target - Duration::from_micros(500));
        audit.record_presentation(
            0,
            Some(1),
            target + Duration::from_millis(4),
            &tick(deadline, target),
            Some(2),
            true,
            false,
        );
        let worst = audit.worst_late_frame_by_output[0].expect("late frame recorded");
        assert_eq!(audit.late_frames_by_output[0], 1);
        assert_eq!(worst.slow_stage(), "flutter");
        assert_eq!(worst.late_us, 4000);
        assert_eq!(worst.ready_us, Some(-1000));
        assert_eq!(worst.submitted_us, Some(-500));

        // Everything in time, flipped an edge late: the panel latch.
        let frame = LateFrame {
            ready_us: Some(-3000),
            gpu_done_us: Some(-2500),
            submitted_us: Some(-1000),
            ..worst
        };
        assert_eq!(frame.slow_stage(), "display");
        let frame = LateFrame {
            gpu_done_us: Some(200),
            ..frame
        };
        assert_eq!(frame.slow_stage(), "gpu");
    }

    #[test]
    fn wake_from_idle_reanchoring_flip_does_not_count_as_missed_vblank() {
        let interval = Duration::from_micros(16_658);
        let stale_deadline = Instant::now();
        let stale_target = stale_deadline + interval;
        let wake_tick = FrameTick {
            output: OutputId(1),
            sequence: 120,
            nominal_interval: interval,
            effective_interval: interval,
            interval,
            render_deadline: stale_deadline,
            presentation_target: stale_target,
        };
        let mut audit = OutputSchedulerAudit::new(3, vec![OutputId(1)]);
        audit.submitted_at[0] = Some(stale_deadline + Duration::from_millis(1));

        // Even if the panel exits PSR/DRRS past the stale pre-idle target, the
        // re-anchoring wake flip must not count as a bogus missed vblank.
        let wake_edge = stale_target + Duration::from_millis(10);
        audit.record_presentation(0, Some(0), wake_edge, &wake_tick, Some(200), true, true);
        assert_eq!(audit.physical_presentations, 1);
        assert_eq!(audit.missed_vblanks, 0);
        assert_eq!(audit.missed_vblanks_by_output[0], 0);
        assert_eq!(audit.late_frames_by_output[0], 0);
        assert_eq!(audit.submit_to_presentation.samples, 1);
        assert_eq!(audit.last_presented_at[0], Some(wake_edge));
        assert_eq!(audit.last_sequences[0], Some(200));

        // Frame 2 (steady-state) is judged normally against its re-anchored target.
        let frame2_target = wake_edge + interval;
        let frame2_tick = FrameTick {
            sequence: 121,
            render_deadline: wake_edge,
            presentation_target: frame2_target,
            ..wake_tick
        };
        audit.record_presentation(
            0,
            Some(1),
            frame2_target + interval,
            &frame2_tick,
            Some(202),
            true,
            false,
        );
        assert_eq!(audit.missed_vblanks, 1);
        assert_eq!(audit.late_frames_by_output[0], 1);
    }
}

#[cfg(test)]
mod submit_lead_tests {
    use super::*;

    fn sample_frame(deadline: Instant, interval: Duration) -> OutputFrame {
        OutputFrame {
            delivery: None,
            index: 0,
            owns_output_slot: true,
            capture_revision: 0,
            request: OutputFrameRequest {
                tick: FrameTick {
                    output: OutputId(1),
                    sequence: 2,
                    nominal_interval: interval,
                    effective_interval: interval,
                    interval,
                    render_deadline: deadline,
                    presentation_target: deadline + interval,
                },
                dirty_serial: 1,
                lock_frame_token: 0,
                fingerprint_epoch: 0,
                cursor: FrameCursor::Absent,
                must_present: true,
            },
            published_at: deadline,
            fence_signaled_at: Some(deadline),
            submitted_at: deadline,
            in_fences_ready: false,
            used_submit_lead: Duration::ZERO,
            switched_mode: false,
            wake_from_idle: false,
            feedback: Vec::new(),
            direct: None,
            render_fence: None,
        }
    }

    #[test]
    fn elapsed_successor_is_kept_when_replacement_tick_was_already_consumed() {
        let interval = Duration::from_nanos(11_111_111);
        let t1 = Instant::now();
        let t2 = t1 + interval;
        let t3 = t2 + interval;
        let ready = sample_frame(t1, interval);
        // Flip completed 0.1ms after t2, after the timeline already consumed t2
        // and advanced next_tick to t3: dropping ready would leave a 2-refresh
        // blank hole at t3.
        assert_eq!(
            ready_successor_replaceable(false, &ready, t2 + Duration::from_micros(100), || {
                Some(t3)
            }),
            Some(false),
        );
        // Flip completed before t2 was consumed: next_tick is still t2, so
        // dropping ready lets t2 render a fresh replacement for t3.
        assert_eq!(
            ready_successor_replaceable(false, &ready, t2 - Duration::from_micros(100), || {
                Some(t2)
            }),
            Some(true),
        );
        // Unconditional render_ahead never drops ready.
        assert_eq!(
            ready_successor_replaceable(true, &ready, t2 - Duration::from_micros(100), || {
                Some(t2)
            }),
            Some(false),
        );
        // Flip completed well ahead of t2: ready has not elapsed yet.
        assert_eq!(
            ready_successor_replaceable(false, &ready, t1 + Duration::from_millis(2), || Some(t2)),
            None,
        );
    }

    #[test]
    fn known_blanking_preserves_driver_margin_before_its_earliest_edge() {
        let blanking = Duration::from_nanos(925_926);
        let period = Duration::from_nanos(8_333_333);
        assert_eq!(
            kms_submit_lead(blanking, period),
            Duration::from_nanos(1_925_926)
        );
        assert_eq!(
            kms_submit_lead(Duration::ZERO, period),
            Duration::from_millis(1)
        );
    }

    #[test]
    fn high_refresh_and_invalid_periods_cannot_select_an_earlier_edge() {
        for period in [
            Duration::ZERO,
            Duration::from_nanos(1),
            Duration::from_nanos(2_083_333),
            Duration::from_millis(4),
        ] {
            let lead = kms_submit_lead(Duration::MAX, period);
            assert_eq!(lead, period / 2);
        }
    }

    #[test]
    fn elapsed_submit_target_advances_to_next_achievable_edge() {
        let period = Duration::from_nanos(11_111_111);
        let t0 = Instant::now();
        let t1 = t0 + period;
        let t2 = t1 + period;
        let t3 = t2 + period;
        let now = t1 + Duration::from_micros(200);
        // On-time future target is untouched.
        assert_eq!(next_achievable_submit_target(t2, Some(t1), period, now), t2);
        // One-frame-behind target advances to the next edge after last_edge.
        assert_eq!(next_achievable_submit_target(t1, Some(t1), period, now), t2);
        // Two-frames-behind target also anchors cleanly to last_edge + period
        // (even if presentation_target had prior phase-kick skew).
        assert_eq!(
            next_achievable_submit_target(t0 - Duration::from_micros(450), Some(t1), period, now),
            t2
        );
        // If now has already passed last_edge + period, jump to the next future edge.
        assert_eq!(
            next_achievable_submit_target(
                t1,
                Some(t1),
                period,
                t2 + Duration::from_micros(300),
            ),
            t3
        );
        // Without a prior edge, target is untouched.
        assert_eq!(next_achievable_submit_target(t0, None, period, now), t0);
    }

    #[test]
    fn wake_from_idle_submits_immediately_and_preserves_steady_state_vrr_and_switches() {
        let period_60 = Duration::from_micros(16_658);
        let lead_60 = kms_submit_lead(Duration::from_micros(500), period_60);
        let t0 = Instant::now();

        // First flip with no anchored edge yet submits immediately.
        let target = t0 + period_60;
        assert_eq!(
            resolve_submit_schedule(false, false, target, None, period_60, lead_60, t0),
            SubmitSchedule {
                submit_target: t0,
                submit_lead: Duration::ZERO,
                wake_from_idle: true,
            }
        );

        // Idle gap of 2 seconds (~120 periods on PSR/DRRS 60.033 Hz eDP-1)
        // bypasses the stale pre-idle target and submits immediately.
        let wake_2s = t0 + Duration::from_secs(2);
        let stale_target = wake_2s + Duration::from_millis(12);
        assert_eq!(
            resolve_submit_schedule(
                false,
                false,
                stale_target,
                Some(t0),
                period_60,
                lead_60,
                wake_2s,
            ),
            SubmitSchedule {
                submit_target: wake_2s,
                submit_lead: Duration::ZERO,
                wake_from_idle: true,
            }
        );

        // Exact 3-period boundary triggers wake-from-idle immediate submission.
        let at_threshold = t0 + period_60 * WAKE_FROM_IDLE_PERIODS;
        let threshold_target = at_threshold + Duration::from_millis(10);
        assert_eq!(
            resolve_submit_schedule(
                false,
                false,
                threshold_target,
                Some(t0),
                period_60,
                lead_60,
                at_threshold,
            ),
            SubmitSchedule {
                submit_target: at_threshold,
                submit_lead: Duration::ZERO,
                wake_from_idle: true,
            }
        );

        // Just below 3 periods (including steady-state 60 Hz, 30 fps, and
        // 24 fps 3:2 pulldown where submission occurs ~2.x periods after t0)
        // preserves normal pre-vblank pacing.
        for elapsed in [
            Duration::from_millis(2),
            period_60 + Duration::from_millis(2),
            period_60 * 2 + Duration::from_millis(5),
            period_60 * WAKE_FROM_IDLE_PERIODS - Duration::from_micros(1),
        ] {
            let now = t0 + elapsed;
            let future_target = now + Duration::from_millis(10);
            assert_eq!(
                resolve_submit_schedule(
                    false,
                    false,
                    future_target,
                    Some(t0),
                    period_60,
                    lead_60,
                    now,
                ),
                SubmitSchedule {
                    submit_target: future_target,
                    submit_lead: lead_60,
                    wake_from_idle: false,
                }
            );
        }

        // Steady-state 120 Hz one-frame-behind catch-up still anchors to the
        // next achievable edge instead of submitting immediately after last_edge.
        let period_120 = Duration::from_nanos(8_333_333);
        let lead_120 = kms_submit_lead(Duration::from_micros(300), period_120);
        let t1 = t0 + period_120;
        let catchup_now = t1 + Duration::from_micros(250);
        assert_eq!(
            resolve_submit_schedule(
                false,
                false,
                t1,
                Some(t1),
                period_120,
                lead_120,
                catchup_now,
            ),
            SubmitSchedule {
                submit_target: t1 + period_120,
                submit_lead: lead_120,
                wake_from_idle: false,
            }
        );

        // Seamless MODE_ID refresh switch keeps its half-period submit lead
        // even after an idle pause.
        let switch_lead = switch_submit_lead(period_120);
        assert_eq!(
            resolve_submit_schedule(
                false,
                true,
                stale_target,
                Some(t0),
                period_120,
                switch_lead,
                wake_2s,
            ),
            SubmitSchedule {
                submit_target: stale_target,
                submit_lead: switch_lead,
                wake_from_idle: false,
            }
        );

        // VRR outputs never take the fixed-refresh wake-from-idle bypass.
        assert_eq!(
            resolve_submit_schedule(
                true,
                false,
                stale_target,
                Some(t0),
                period_60,
                lead_60,
                wake_2s,
            ),
            SubmitSchedule {
                submit_target: stale_target,
                submit_lead: lead_60,
                wake_from_idle: false,
            }
        );
        assert_eq!(
            resolve_submit_schedule(true, false, target, None, period_60, lead_60, t0),
            SubmitSchedule {
                submit_target: target,
                submit_lead: lead_60,
                wake_from_idle: false,
            }
        );
    }

    #[test]
    fn adaptive_submit_lead_widens_only_after_repeated_gpu_ready_latch_misses() {
        let period = Duration::from_nanos(8_118_400);
        let blanking = Duration::from_micros(109);
        let base_lead = kms_submit_lead(blanking, period);
        assert_eq!(base_lead, Duration::from_micros(1_109));

        let mut lead = AdaptiveSubmitLead::default();
        assert_eq!(lead.effective(blanking, period), base_lead);

        // Single transient miss followed by clean hits leaves base lead intact.
        assert_eq!(
            lead.observe(period + base_lead, period, base_lead, base_lead),
            None
        );
        assert_eq!(
            lead.observe(Duration::from_micros(1_100), period, base_lead, base_lead),
            None
        );
        assert_eq!(
            lead.observe(Duration::from_micros(1_100), period, base_lead, base_lead),
            None
        );
        assert_eq!(lead.extra, Duration::ZERO);

        // Late-arriving commits (phase snap / host stall) do not widen lead.
        for _ in 0..4 {
            assert_eq!(
                lead.observe(
                    period + Duration::from_micros(400),
                    period,
                    base_lead,
                    base_lead,
                ),
                None
            );
        }
        assert_eq!(lead.extra, Duration::ZERO);

        // Two consecutive GPU-ready latch misses widen lead past a 1.5 ms driver cutoff.
        assert_eq!(
            lead.observe(period + base_lead, period, base_lead, base_lead),
            None
        );
        let widened = lead
            .observe(period + base_lead, period, base_lead, base_lead)
            .expect("second consecutive latch miss must widen lead");
        assert_eq!(widened, base_lead + ADAPTIVE_LATCH_STEP_MARGIN);
        assert_eq!(lead.effective(blanking, period), widened);
        assert!(widened > Duration::from_micros(1_500));

        // Sustained clean presentations gradually decay extra lead back down.
        for _ in 0..ADAPTIVE_LATCH_DECAY_STREAK {
            assert_eq!(
                lead.observe(Duration::from_micros(1_100), period, base_lead, widened),
                None
            );
        }
        assert_eq!(
            lead.effective(blanking, period),
            widened - ADAPTIVE_LATCH_DECAY_STEP
        );

        // Further misses widen again, capped at half the physical period.
        for _ in 0..10 {
            let current = lead.effective(blanking, period);
            let _ = lead.observe(period + current, period, base_lead, current);
        }
        assert_eq!(lead.effective(blanking, period), period / 2);

        lead.reset();
        assert_eq!(lead.effective(blanking, period), base_lead);
    }

    #[test]
    fn scheduled_in_flight_frame_is_tracked_by_presentation_watchdog() {
        let interval = Duration::from_millis(8);
        let t0 = Instant::now();
        let mut frames = OutputPipelineFrames::default();
        frames
            .install_ready(sample_frame(t0, interval))
            .expect("install ready");
        frames
            .schedule_ready(
                CommitId { stream: 0, frame: 0 },
                Some(t0),
                t0 + interval,
                None,
                Duration::from_millis(1),
                false,
                false,
            )
            .expect("schedule ready");

        let (frame, since) = frames
            .in_flight_since()
            .expect("scheduled frame must be visible to watchdog");
        assert_eq!(frame.index, 0);
        assert_eq!(since, t0);
        let timeout = presentation_stall_timeout(false);
        assert!(presentation_stall_age(since, t0 + Duration::from_secs(1), timeout).is_none());
        assert_eq!(
            presentation_watchdog_remaining(since, t0 + Duration::from_millis(500), timeout),
            Duration::from_millis(1_500)
        );
        assert!(presentation_stall_age(since, t0 + timeout, timeout).is_some());
    }

    #[test]
    fn a_slow_panel_is_no_presentation_stall() {
        let t0 = Instant::now();
        let slow = t0 + Duration::from_secs(3);
        assert!(presentation_stall_age(t0, slow, presentation_stall_timeout(false)).is_some());
        assert!(presentation_stall_age(t0, slow, presentation_stall_timeout(true)).is_none());
        assert!(
            presentation_stall_age(
                t0,
                t0 + DPMS_WAKE_RECOVERY_TIMEOUT,
                presentation_stall_timeout(true)
            )
            .is_some()
        );
    }

    #[test]
    fn a_power_off_ends_with_its_own_page_flip_event() {
        let t0 = Instant::now();
        let dark = t0 + Duration::from_millis(300);
        let mut off = KmsPowerOff::InFlight(t0);
        // The loop goes on meanwhile, and the output still counts as lit.
        assert!(!off.over(t0 + Duration::from_millis(299)));
        assert_eq!(off.completed(dark), Some(Duration::from_millis(300)));
        assert!(off.over(dark));
        // A later event on the CRTC is a frame's.
        assert_eq!(off.completed(dark), None);
    }

    #[test]
    fn a_power_off_without_an_event_does_not_hold_the_next_wake() {
        let t0 = Instant::now();
        let off = KmsPowerOff::InFlight(t0);
        let limit = t0 + DPMS_WAKE_RECOVERY_TIMEOUT;
        assert!(!off.over(limit - Duration::from_millis(1)));
        assert!(off.over(limit));
    }

    #[test]
    fn deferred_completion_arms_submitted_wake_without_normal_wakeups() {
        use smithay::reexports::calloop::EventLoop;
        use smithay::reexports::calloop::ping::make_ping;

        let mut event_loop: EventLoop<'_, usize> = EventLoop::try_new().expect("event loop");
        let (ping, source) = make_ping().expect("ping");
        event_loop
            .handle()
            .insert_source(source, |(), _, wakes: &mut usize| {
                *wakes += 1;
            })
            .expect("insert ping");
        let events = VolitionEvents::new(ping);
        let mut wakes = 0usize;
        let commit = CommitId { stream: 0, frame: 0 };

        // Normal Submitted does not wake the loop.
        events.report(volition::Event::Submitted {
            instance: 1,
            commit,
            submitted_at: Instant::now(),
            in_fences_ready: true,
        });
        event_loop
            .dispatch(Duration::ZERO, &mut wakes)
            .expect("dispatch");
        assert_eq!(wakes, 0);
        assert!(events.has_pending());
        let mut drained = Vec::new();
        events.drain_into(&mut drained);
        assert_eq!(drained.len(), 1);
        assert!(!events.has_pending());

        // Arming while empty wakes on the next Submitted.
        events.request_submitted_wake();
        event_loop
            .dispatch(Duration::ZERO, &mut wakes)
            .expect("dispatch");
        assert_eq!(wakes, 0);
        events.report(volition::Event::Submitted {
            instance: 1,
            commit,
            submitted_at: Instant::now(),
            in_fences_ready: true,
        });
        event_loop
            .dispatch(Duration::ZERO, &mut wakes)
            .expect("dispatch");
        assert_eq!(wakes, 1);

        // Arming when Submitted is already queued wakes immediately.
        events.request_submitted_wake();
        event_loop
            .dispatch(Duration::ZERO, &mut wakes)
            .expect("dispatch");
        assert_eq!(wakes, 2);
    }

    #[test]
    fn ready_fence_slot_supports_unwatched_discard_and_pending_discard_claim() {
        let fd = OwnedFd::from(std::fs::File::open("/dev/null").expect("open /dev/null"));
        let mut slot = ReadyFenceSlot::default();
        assert!(slot.is_available());
        slot.claim(Some(fd), 1, 77, false)
            .expect("claim unwatched");
        assert!(!slot.signaled);
        assert!(!slot.watched);
        assert!(slot.fence.is_some());

        slot.discard_user_when_signaled()
            .expect("discard pending user");
        assert!(slot.fence.take().is_some());
        slot.watched = true;
        assert!(slot.mark_signaled(77));
        slot.release_user().expect("release user");
        assert!(slot.is_available());

        // Async CursorRejected retirement claims an idle slot directly for discard.
        slot.claim_pending_discard(88)
            .expect("claim pending discard");
        assert!(!slot.is_available());
        assert!(slot.watched);
        assert_eq!(slot.discard_users_on_signal, 1);
        assert!(slot.mark_signaled(88));
        slot.release_user().expect("release rejected user");
        assert!(slot.is_available());
    }
}

#[cfg(test)]
mod direct_bypass_tests {
    use super::*;

    fn pure_direct_inputs() -> DirectBypassPipelineInputs {
        DirectBypassPipelineInputs {
            planes_on: true,
            planes_disabled: false,
            powering_off: false,
            wake_modeset: false,
            wake_frame_pending: false,
            has_ready: false,
            has_pending_refresh: false,
            cursor: FrameCursor::Absent,
            scanning_cursor: FrameCursor::Absent,
            hardware_cursor_wanted: false,
            has_baseline: true,
            scanning_direct: Some(DirectOverlayContract {
                overlay: None,
                overlay_extra: None,
                transparent: false,
                key: None,
                kept: false,
            }),
            in_flight: None,
            overlay_on: false,
            overlay_key: None,
        }
    }

    #[test]
    fn pipeline_direct_bypass_eligibility_enforces_all_invariants() {
        // Pure fullscreen direct scanout -> eligible.
        let base = pure_direct_inputs();
        assert!(pipeline_direct_bypass_eligible(base));

        // Direct scanout with hardware cursor already on plane -> eligible.
        assert!(pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            cursor: FrameCursor::Plane,
            scanning_cursor: FrameCursor::Plane,
            hardware_cursor_wanted: true,
            ..base
        }));

        // Direct scanout with static transparent overlay on screen -> eligible.
        let static_overlay = DirectOverlayContract {
            overlay: Some([0, 0, 128, 64]),
            overlay_extra: None,
            transparent: true,
            key: Some(0xABCD),
            kept: true,
        };
        assert!(pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            scanning_direct: Some(static_overlay),
            overlay_on: true,
            overlay_key: Some(0xABCD),
            ..base
        }));

        // Pipelined in-flight kept overlay frame -> eligible.
        assert!(pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            scanning_direct: Some(static_overlay),
            in_flight: Some(Some(static_overlay)),
            overlay_on: true,
            overlay_key: Some(0xABCD),
            ..base
        }));

        // Non-direct output -> fallback.
        assert!(!pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            scanning_direct: None,
            ..base
        }));

        // Composed frame in-flight -> fallback.
        assert!(!pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            in_flight: Some(None),
            ..base
        }));

        // First non-kept overlay direct frame still in-flight -> fallback.
        assert!(!pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            scanning_direct: Some(static_overlay),
            in_flight: Some(Some(DirectOverlayContract {
                kept: false,
                ..static_overlay
            })),
            overlay_on: true,
            overlay_key: Some(0xABCD),
            ..base
        }));

        // Opaque overlay depends on cover pixels -> fallback.
        assert!(!pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            scanning_direct: Some(DirectOverlayContract {
                transparent: false,
                ..static_overlay
            }),
            overlay_on: true,
            overlay_key: Some(0xABCD),
            ..base
        }));

        // Live glass above cover (key == None) -> fallback.
        assert!(!pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            scanning_direct: Some(DirectOverlayContract {
                key: None,
                ..static_overlay
            }),
            overlay_on: true,
            overlay_key: None,
            ..base
        }));

        // Overlay turned off or key mismatch -> fallback.
        assert!(!pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            scanning_direct: Some(static_overlay),
            overlay_on: false,
            overlay_key: Some(0xABCD),
            ..base
        }));
        assert!(!pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            scanning_direct: Some(static_overlay),
            overlay_on: true,
            overlay_key: Some(0xDEAD),
            ..base
        }));

        // Software cursor, withheld cursor, or cursor-mode transition -> fallback.
        assert!(!pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            cursor: FrameCursor::Image,
            scanning_cursor: FrameCursor::Image,
            ..base
        }));
        assert!(!pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            cursor: FrameCursor::Withheld,
            scanning_cursor: FrameCursor::Withheld,
            ..base
        }));
        assert!(!pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            cursor: FrameCursor::Plane,
            scanning_cursor: FrameCursor::Absent,
            hardware_cursor_wanted: true,
            ..base
        }));

        // Planes off/disabled, power-off, wake, occupied ready slot, pending
        // refresh switch, or missing baseline -> fallback.
        assert!(!pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            planes_on: false,
            ..base
        }));
        assert!(!pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            planes_disabled: true,
            ..base
        }));
        assert!(!pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            powering_off: true,
            ..base
        }));
        assert!(!pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            wake_modeset: true,
            ..base
        }));
        assert!(!pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            wake_frame_pending: true,
            ..base
        }));
        assert!(!pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            has_ready: true,
            ..base
        }));
        assert!(!pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            has_pending_refresh: true,
            ..base
        }));
        assert!(!pipeline_direct_bypass_eligible(DirectBypassPipelineInputs {
            has_baseline: false,
            ..base
        }));
    }

    #[test]
    fn bypassed_ready_frame_audit_and_pipeline_retirement_do_not_claim_fence_slots() {
        let now = Instant::now();
        let interval = Duration::from_millis(8);
        let mut audit = OutputSchedulerAudit::new(3, vec![OutputId(1)]);
        audit.record_direct_bypass(0, 11, now);
        assert_eq!(audit.direct_bypass_frames, 1);
        assert_eq!(audit.ready_published, 1);
        assert_eq!(audit.ready_with_fence, 0);

        // A bypassed OutputFrame (`owns_output_slot: false`) flows through
        // OutputPipelineFrames without touching ReadyFenceSlot.
        let mut frames = OutputPipelineFrames::default();
        let fence_slot = ReadyFenceSlot::default();
        frames
            .install_ready(OutputFrame {
                delivery: None,
                index: 0,
                owns_output_slot: false,
                capture_revision: 0,
                request: OutputFrameRequest {
                    tick: FrameTick {
                        output: OutputId(1),
                        sequence: 7,
                        nominal_interval: interval,
                        effective_interval: interval,
                        interval,
                        render_deadline: now,
                        presentation_target: now + interval,
                    },
                    dirty_serial: 3,
                    lock_frame_token: 0,
                    fingerprint_epoch: 0,
                    cursor: FrameCursor::Absent,
                    must_present: true,
                },
                published_at: now,
                fence_signaled_at: Some(now),
                submitted_at: now,
                in_fences_ready: false,
                used_submit_lead: Duration::ZERO,
                switched_mode: false,
                wake_from_idle: false,
                feedback: Vec::new(),
                direct: None,
                render_fence: None,
            })
            .expect("install bypassed ready frame");
        let commit = CommitId { stream: 0, frame: 0 };
        frames
            .schedule_ready(
                commit,
                Some(now),
                now + Duration::from_millis(8),
                None,
                Duration::from_millis(1),
                false,
                false,
            )
            .unwrap();
        frames.acknowledge_submission(commit, now, true).unwrap();
        let CompletionRetirement::Retired(retired) = frames.retire_completion() else {
            panic!("bypassed frame must retire cleanly");
        };
        assert!(!retired.owns_output_slot);
        assert!(fence_slot.is_available());
    }

    #[test]
    fn retained_replay_audit_tracks_counter_independently_of_direct_bypass() {
        let mut audit = OutputSchedulerAudit::new(3, vec![OutputId(1)]);
        assert_eq!(audit.retained_replay_frames, 0);
        assert_eq!(audit.direct_bypass_frames, 0);
        audit.record_retained_replay();
        audit.record_retained_replay();
        assert_eq!(audit.retained_replay_frames, 2);
        assert_eq!(audit.direct_bypass_frames, 0);
    }

    #[test]
    fn retained_replay_eligibility_supports_fixed_refresh_render_ahead() {
        // Occupied Ready slot blocks replay when render_ahead is off or on VRR.
        assert!(!pipeline_retained_replay_eligible(
            false, false, false, false, false, false, false, true
        ));
        assert!(!pipeline_retained_replay_eligible(
            false, false, true, true, false, false, false, true
        ));
        // Fixed-refresh render_ahead allows lookahead replay while composed Ready is occupied.
        assert!(pipeline_retained_replay_eligible(
            false, false, true, false, false, false, false, true
        ));
        // A direct frame already waiting in Ready still blocks retained replay.
        assert!(!pipeline_retained_replay_eligible(
            false, false, true, false, false, false, true, true
        ));
        // Cursor placement change or power-off blocks replay.
        assert!(!pipeline_retained_replay_eligible(
            false, true, true, false, false, false, false, false
        ));
        assert!(!pipeline_retained_replay_eligible(
            true, true, true, false, false, false, false, true
        ));
    }

    fn test_direct(
        overlay: Option<[i32; 4]>,
        strip: Option<[i32; 4]>,
        underlay: Option<(usize, u64)>,
    ) -> plane_candidates::Direct {
        use smithay::backend::allocator::dmabuf::{Dmabuf, DmabufFlags};
        use smithay::backend::allocator::{Fourcc, Modifier};
        let mut builder = Dmabuf::builder(
            (256, 256),
            Fourcc::Xrgb8888,
            Modifier::Linear,
            DmabufFlags::empty(),
        );
        let fd: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        assert!(builder.add_plane(fd, 0, 256 * 4));
        let cover = plane_candidates::Cover::Buffer {
            buffer: plane_candidates::PlaneBuffer {
                dmabuf: builder.build().unwrap(),
                guard: None,
                source: [0.0, 0.0, 256.0, 256.0],
                target: [0, 0, 256, 256],
                ycbcr: None,
            },
            above: 1,
            overlay: Some([0, 0, 256, 256]),
            overlay_extra: None,
            strip: None,
            cover_layer: None,
            cover_over_material: false,
            underlay: Some((1, 0x1)),
            glass: 0,
            reads: [0; 4],
            cursor: false,
            held: false,
        };
        let mut direct = cover
            .direct((256, 256), true, true)
            .expect("base direct template");
        direct.overlay = overlay;
        direct.strip = strip;
        direct.underlay = underlay;
        direct.transparent = overlay.is_some();
        direct
    }

    fn test_direct_hold(
        overlay: Option<[i32; 4]>,
        strip: Option<[i32; 4]>,
        underlay: Option<(usize, u64)>,
    ) -> DirectHold {
        DirectHold {
            direct: test_direct(overlay, strip, underlay),
            framebuffer: None,
            colour: Vec::new(),
            acquire_watched: false,
        }
    }

    fn test_output_frame_with_direct(direct: Option<DirectHold>) -> OutputFrame {
        let now = Instant::now();
        let interval = Duration::from_millis(8);
        OutputFrame {
            delivery: None,
            index: 0,
            owns_output_slot: true,
            capture_revision: 1,
            request: OutputFrameRequest {
                tick: FrameTick {
                    output: OutputId(1),
                    sequence: 1,
                    nominal_interval: interval,
                    effective_interval: interval,
                    interval,
                    render_deadline: now,
                    presentation_target: now + interval,
                },
                dirty_serial: 1,
                lock_frame_token: 0,
                fingerprint_epoch: 0,
                cursor: FrameCursor::Absent,
                must_present: false,
            },
            published_at: now,
            fence_signaled_at: Some(now),
            submitted_at: now,
            in_fences_ready: false,
            used_submit_lead: Duration::ZERO,
            switched_mode: false,
            wake_from_idle: false,
            feedback: Vec::new(),
            direct,
            render_fence: None,
        }
    }

    #[test]
    fn direct_uses_retained_replay_distinguishes_bypass_strip_and_underlay() {
        let whole = [0, 0, 256, 256];
        let strip_rect = [0, 224, 256, 256];

        // Bare client direct and client+overlay direct belong to Track 3A bypass.
        assert!(!direct_uses_retained_replay(&test_direct(None, None, None)));
        assert!(!direct_uses_retained_replay(&test_direct(
            Some(strip_rect),
            None,
            None
        )));

        // Strip+overlay and underlay+overlay use Stagecraft retained replay.
        assert!(direct_uses_retained_replay(&test_direct(
            Some(strip_rect),
            Some(strip_rect),
            None
        )));
        assert!(direct_uses_retained_replay(&test_direct(
            Some(whole),
            None,
            Some((1, 0xCAFE))
        )));

        // Malformed underlay or strip without an overlay plane blocks replay.
        assert!(!direct_uses_retained_replay(&test_direct(
            None,
            None,
            Some((1, 0xCAFE))
        )));
        assert!(!direct_uses_retained_replay(&test_direct(
            None,
            Some(strip_rect),
            None
        )));
    }

    #[test]
    fn the_newest_frame_is_the_one_a_flip_shows_last() {
        let mut frames = OutputPipelineFrames::default();
        assert!(frames.newest().is_none());
        frames.in_flight = Some(InFlightFrame::Submitted(test_output_frame_with_direct(
            None,
        )));
        assert!(frames.newest().is_some_and(|frame| frame.direct.is_none()));
        frames
            .install_ready(test_output_frame_with_direct(Some(test_direct_hold(
                None, None, None,
            ))))
            .expect("the ready slot is free");
        assert!(frames.newest().is_some_and(|frame| frame.direct.is_some()));
    }

    #[test]
    fn retained_replay_eligibility_supports_underlay_direct_holds() {
        let whole = [0, 0, 256, 256];
        let strip_rect = [0, 224, 256, 256];

        // Ready slot inspection distinguishes underlay/strip direct holds from client bypass holds.
        let mut frames = OutputPipelineFrames::default();
        assert!(!frames.ready_blocks_retained_replay());

        frames
            .install_ready(test_output_frame_with_direct(Some(test_direct_hold(
                Some(whole),
                None,
                Some((1, 0xABCD)),
            ))))
            .expect("install underlay ready");
        assert!(!frames.ready_blocks_retained_replay());
        let _ = frames.take_ready();

        frames
            .install_ready(test_output_frame_with_direct(Some(test_direct_hold(
                Some(strip_rect),
                Some(strip_rect),
                None,
            ))))
            .expect("install strip ready");
        assert!(!frames.ready_blocks_retained_replay());
        let _ = frames.take_ready();

        frames
            .install_ready(test_output_frame_with_direct(Some(test_direct_hold(
                None, None, None,
            ))))
            .expect("install client direct ready");
        assert!(frames.ready_blocks_retained_replay());
        let _ = frames.take_ready();

        frames
            .install_ready(test_output_frame_with_direct(Some(test_direct_hold(
                Some(strip_rect),
                None,
                None,
            ))))
            .expect("install client+overlay ready");
        assert!(frames.ready_blocks_retained_replay());
        let _ = frames.take_ready();

        // Pipeline eligibility with underlay direct holds across scanning, in-flight, and ready.
        let underlay_hold = test_direct_hold(Some(whole), None, Some((1, 0xABCD)));
        let client_hold = test_direct_hold(Some(strip_rect), None, None);
        let blocks = |hold: Option<&DirectHold>| {
            hold.is_some_and(|h| !direct_uses_retained_replay(&h.direct))
        };

        // Underlay scanning + empty Ready -> eligible.
        assert!(pipeline_retained_replay_eligible(
            false,
            true,
            false,
            false,
            blocks(Some(&underlay_hold)),
            false,
            false,
            true,
        ));
        // Underlay scanning + underlay in-flight + empty Ready -> eligible.
        assert!(pipeline_retained_replay_eligible(
            false,
            true,
            false,
            false,
            blocks(Some(&underlay_hold)),
            blocks(Some(&underlay_hold)),
            false,
            true,
        ));
        // Underlay scanning + underlay in-flight + underlay Ready under fixed-refresh render_ahead -> eligible.
        assert!(pipeline_retained_replay_eligible(
            false,
            false,
            true,
            false,
            blocks(Some(&underlay_hold)),
            blocks(Some(&underlay_hold)),
            blocks(Some(&underlay_hold)),
            true,
        ));
        // Occupied underlay Ready still blocks when render_ahead is off or on VRR.
        assert!(!pipeline_retained_replay_eligible(
            false,
            false,
            false,
            false,
            blocks(Some(&underlay_hold)),
            blocks(Some(&underlay_hold)),
            blocks(Some(&underlay_hold)),
            true,
        ));
        assert!(!pipeline_retained_replay_eligible(
            false,
            false,
            true,
            true,
            blocks(Some(&underlay_hold)),
            blocks(Some(&underlay_hold)),
            blocks(Some(&underlay_hold)),
            true,
        ));
        // Client direct hold on scanning, in-flight, or ready blocks retained replay.
        assert!(!pipeline_retained_replay_eligible(
            false,
            true,
            true,
            false,
            blocks(Some(&client_hold)),
            blocks(Some(&underlay_hold)),
            false,
            true,
        ));
        assert!(!pipeline_retained_replay_eligible(
            false,
            true,
            true,
            false,
            blocks(Some(&underlay_hold)),
            blocks(Some(&client_hold)),
            false,
            true,
        ));
        assert!(!pipeline_retained_replay_eligible(
            false,
            false,
            true,
            false,
            blocks(Some(&underlay_hold)),
            blocks(Some(&underlay_hold)),
            blocks(Some(&client_hold)),
            true,
        ));
        // Cursor mode change or power-off blocks underlay retained replay.
        assert!(!pipeline_retained_replay_eligible(
            false,
            true,
            false,
            false,
            blocks(Some(&underlay_hold)),
            false,
            false,
            false,
        ));
        assert!(!pipeline_retained_replay_eligible(
            true,
            true,
            false,
            false,
            blocks(Some(&underlay_hold)),
            false,
            false,
            true,
        ));
    }
}

#[cfg(test)]
mod idle_vrr_hold_tests {
    use super::*;

    const ONE_TWENTY_HZ: Duration = Duration::from_nanos(8_333_333);
    const SIXTY_HZ: Duration = Duration::from_nanos(16_666_667);
    const FORTY_EIGHT_HZ: Duration = Duration::from_nanos(20_833_333);
    const THIRTY_HZ: Duration = Duration::from_nanos(33_333_333);

    fn pudding_mode(vfp: u16) -> Mode {
        let mut raw = drm_ffi::drm_mode_modeinfo::default();
        raw.clock = 452_424;
        raw.hdisplay = 1220;
        raw.hsync_start = 1220 + 62;
        raw.hsync_end = 1220 + 62 + 16;
        raw.htotal = 1220 + 62 + 16 + 80;
        raw.vdisplay = 2656;
        raw.vsync_start = 2656 + vfp;
        raw.vsync_end = 2656 + vfp + 2;
        raw.vtotal = 2656 + vfp + 2 + 25;
        Mode::from(raw)
    }

    #[test]
    fn a_panel_whose_minimum_is_its_mode_rate_keeps_no_idle_repeat() {
        // The fallback minimum on a 60 Hz panel: a repeat every 14.7 ms
        // would land before each refresh (#388).
        assert_eq!(idle_vrr_hold(60, Some(SIXTY_HZ)), None);
        assert_eq!(idle_vrr_hold(90, Some(SIXTY_HZ)), None);
        assert_eq!(idle_vrr_hold(30, Some(THIRTY_HZ)), None);
    }

    #[test]
    fn a_panel_with_room_below_its_mode_repeats_just_inside_its_minimum() {
        let hold = idle_vrr_hold(48, Some(SIXTY_HZ)).unwrap();
        assert!(hold > SIXTY_HZ && hold < Duration::from_millis(19));
        let hold = idle_vrr_hold(60, Some(Duration::from_nanos(6_944_444))).unwrap();
        assert!(hold > Duration::from_millis(14) && hold < Duration::from_millis(15));
        for period in [ONE_TWENTY_HZ, SIXTY_HZ, FORTY_EIGHT_HZ] {
            let hold = idle_vrr_hold(30, Some(period)).unwrap();
            assert!(hold > Duration::from_millis(31) && hold < Duration::from_millis(32));
        }
        assert!(idle_vrr_hold(48, None).is_some());
    }

    #[test]
    fn refresh_switch_recomputes_vrr_hold_and_clears_retry_backoff() {
        let mode_120 = pudding_mode(53);
        let mode_60 = pudding_mode(2789);
        let mode_48 = pudding_mode(4157);
        let mode_30 = pudding_mode(8261);

        let vrr_min_hz = Some(30);
        let mut vrr_hold = None;
        let mut vrr_retry_at = Some(Instant::now() + VRR_REFRESH_RETRY_BACKOFF);

        // Initial 120 Hz mode: ~31.33 ms idle hold.
        update_vrr_hold_fields(vrr_min_hz, &mode_120, &mut vrr_hold, &mut vrr_retry_at);
        let hold_120 = vrr_hold.expect("120 Hz has room down to 30 Hz");
        assert!(hold_120 > Duration::from_millis(31) && hold_120 < Duration::from_millis(32));
        assert_eq!(vrr_retry_at, None);

        // Switch presented at 30 Hz: hold must drop to None so idle repeats do
        // not fire before each 33.33 ms frame finishes, and retry backoff clears.
        vrr_retry_at = Some(Instant::now() + VRR_REFRESH_RETRY_BACKOFF);
        update_vrr_hold_fields(vrr_min_hz, &mode_30, &mut vrr_hold, &mut vrr_retry_at);
        assert_eq!(vrr_hold, None);
        assert_eq!(vrr_retry_at, None);

        // Switch presented at 48 Hz / 60 Hz restores the ~31.33 ms hold.
        update_vrr_hold_fields(vrr_min_hz, &mode_48, &mut vrr_hold, &mut vrr_retry_at);
        assert_eq!(vrr_hold, Some(hold_120));
        update_vrr_hold_fields(vrr_min_hz, &mode_60, &mut vrr_hold, &mut vrr_retry_at);
        assert_eq!(vrr_hold, Some(hold_120));

        // Wake modeset reset back to 120 Hz from 30 Hz restores the hold and
        // clears any pending retry backoff.
        update_vrr_hold_fields(vrr_min_hz, &mode_30, &mut vrr_hold, &mut vrr_retry_at);
        assert_eq!(vrr_hold, None);
        vrr_retry_at = Some(Instant::now() + VRR_REFRESH_RETRY_BACKOFF);
        update_vrr_hold_fields(vrr_min_hz, &mode_120, &mut vrr_hold, &mut vrr_retry_at);
        assert_eq!(vrr_hold, Some(hold_120));
        assert_eq!(vrr_retry_at, None);
    }

    #[test]
    fn permanent_kms_refusal_clears_vrr_min_hz_across_subsequent_refresh_switches() {
        let mode_120 = pudding_mode(53);
        let mode_60 = pudding_mode(2789);
        let mode_30 = pudding_mode(8261);

        let mut vrr_min_hz = Some(30);
        let mut vrr_hold = None;
        let mut vrr_retry_at = Some(Instant::now() + VRR_REFRESH_RETRY_BACKOFF);

        update_vrr_hold_fields(vrr_min_hz, &mode_120, &mut vrr_hold, &mut vrr_retry_at);
        assert!(vrr_hold.is_some());

        // Permanent KMS refusal clears minimum, hold, and retry backoff.
        vrr_retry_at = Some(Instant::now() + VRR_REFRESH_RETRY_BACKOFF);
        refuse_idle_vrr_fields(&mut vrr_min_hz, &mut vrr_hold, &mut vrr_retry_at);
        assert_eq!(vrr_min_hz, None);
        assert_eq!(vrr_hold, None);
        assert_eq!(vrr_retry_at, None);

        // Subsequent presented switches and wake resets must not re-enable idle repeats.
        for mode in [&mode_30, &mode_60, &mode_120] {
            update_vrr_hold_fields(vrr_min_hz, mode, &mut vrr_hold, &mut vrr_retry_at);
            assert_eq!(vrr_hold, None);
            assert_eq!(vrr_retry_at, None);
        }
    }
}

#[cfg(test)]
mod switch_submit_lead_tests {
    use super::*;

    #[test]
    fn a_refresh_switch_reaches_kms_before_the_active_lines_end() {
        // sheng at 120 Hz: the active lines end 2.02 ms before the edge.
        let period = Duration::from_nanos(8_333_333);
        let lead = switch_submit_lead(period);
        assert!(lead > Duration::from_micros(2_020));
        assert!(lead > kms_submit_lead(Duration::from_micros(630), period));
        assert!(lead < period);
    }

    #[test]
    fn late_scheduled_frame_is_superseded_by_fresh_successor_but_on_time_frame_is_kept() {
        let period = Duration::from_nanos(8_333_333);
        let t0 = Instant::now();
        let make_frame = |index: usize, target: Instant| OutputFrame {
            delivery: None,
            index,
            owns_output_slot: true,
            capture_revision: (index as u64) + 1,
            request: OutputFrameRequest {
                tick: FrameTick {
                    output: OutputId(1),
                    sequence: index as u64,
                    nominal_interval: period,
                    effective_interval: period,
                    interval: period,
                    render_deadline: target - period,
                    presentation_target: target,
                },
                cursor: FrameCursor::default(),
                dirty_serial: 0,
                must_present: false,
                fingerprint_epoch: 1,
                lock_frame_token: 0,
            },
            published_at: t0,
            fence_signaled_at: Some(t0),
            submitted_at: t0,
            in_fences_ready: false,
            used_submit_lead: Duration::from_millis(1),
            switched_mode: false,
            wake_from_idle: false,
            feedback: Vec::new(),
            direct: None,
            render_fence: None,
        };

        // On-time scheduled frame (submit_target == presentation_target) must not be superseded.
        let on_time = ScheduledFrame {
            commit: CommitId { stream: 0, frame: 0 },
            scheduled_at: t0,
            submit_target: t0 + period,
            frame: make_frame(0, t0 + period),
        };
        let next = make_frame(1, t0 + period * 2);
        assert!(!scheduled_supersedable(false, false, false, &on_time, &next));

        // Phase-locked late frame (targeted V1, pushed to V2) IS superseded by V2 successor.
        let late = ScheduledFrame {
            commit: CommitId { stream: 0, frame: 0 },
            scheduled_at: t0,
            submit_target: t0 + period * 2,
            frame: make_frame(0, t0 + period),
        };
        assert!(scheduled_supersedable(false, false, false, &late, &next));
        // VRR, wake modeset, wake-from-idle, or mode switch refuse superseding.
        assert!(!scheduled_supersedable(true, false, false, &late, &next));
        assert!(!scheduled_supersedable(false, true, false, &late, &next));
        let mut waking_idle = ScheduledFrame {
            commit: CommitId { stream: 0, frame: 0 },
            scheduled_at: t0,
            submit_target: t0 + period * 2,
            frame: make_frame(0, t0 + period),
        };
        waking_idle.frame.wake_from_idle = true;
        assert!(!scheduled_supersedable(
            false,
            false,
            false,
            &waking_idle,
            &next
        ));
        let mut switching = late;
        switching.frame.switched_mode = true;
        assert!(!scheduled_supersedable(false, false, false, &switching, &next));

        // Pipeline state swap moves ready into Scheduled while returning the stale frame.
        let mut frames = OutputPipelineFrames::default();
        frames.install_ready(make_frame(0, t0 + period)).unwrap();
        frames
            .schedule_ready(
                CommitId { stream: 0, frame: 0 },
                Some(t0),
                t0 + period * 2,
                None,
                Duration::from_millis(1),
                false,
                false,
            )
            .unwrap();
        frames.install_ready(make_frame(1, t0 + period * 2)).unwrap();
        let replaced = frames
            .supersede_scheduled_with_ready(CommitId { stream: 0, frame: 1 }, Some(t0))
            .unwrap();
        assert_eq!(replaced.index, 0);
        assert!(frames.ready.is_none());
        assert_eq!(frames.scheduled_commit(), Some(CommitId { stream: 0, frame: 1 }));
        assert_eq!(frames.in_flight.as_ref().unwrap().frame().index, 1);
    }
}
