//! Volition: ordered atomic-KMS presentation lookahead.
//!
//! Volition is Denial's in-tree display synchronization library. It owns the
//! DRM file descriptor, atomic plane requests, and a bounded deadline scheduler
//! which approaches each compositor-selected physical display edge without
//! blocking in a DRM ioctl. The compositor remains responsible for deciding *what*
//! to present, retaining buffers until page-flip completion, and observing
//! render fences before submitting lookahead work.
//!
//! The separation is intentional: changes to KMS submission timing belong in
//! this module; shell, Flutter, Wayland, DPMS, and screenshot policy do not.

use std::cmp::Ordering as CmpOrdering;
use std::collections::BinaryHeap;
use std::fmt;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{
    Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError, sync_channel,
};
use std::thread;
use std::time::{Duration, Instant};

use drm_ffi::mode as drm_mode;
use smithay::reexports::drm::control::{
    AtomicCommitFlags, RawResourceHandle, framebuffer, plane, property,
};

use crate::topology::PixelRect;

/// The primary plane's seven, and a direct frame's two colour properties
/// (`PlaneCommit::with_primary`).
const MAX_ATOMIC_PLANE_PROPERTIES: usize = 9;
/// Each extra plane (cursor or overlay) carries ten rectangle/buffer properties
/// plus an optional `IN_FENCE_FD` property.
const MAX_EXTRA_PLANE_PROPERTIES: usize = 11;
/// The primary plane and up to two extra planes: the cursor and a direct
/// frame's overlay.
const MAX_PLANES: usize = 3;
/// The planes and the CRTC, whose `MODE_ID` a seamless refresh switch sets
/// (`PlaneCommit::with_mode`).
const MAX_OBJECTS: usize = MAX_PLANES + 1;
const MAX_REQUEST_PROPERTIES: usize =
    MAX_ATOMIC_PLANE_PROPERTIES + MAX_EXTRA_PLANE_PROPERTIES * (MAX_PLANES - 1) + 1;
/// Submit far enough ahead of the target for the driver to latch the atomic
/// state for that edge.  The ioctl itself is cheap, and planes with
/// `IN_FENCE_FD` let the kernel wait on the GPU fence up to hardware latch.
const LOOKAHEAD_SUBMIT_LEAD: Duration = Duration::from_millis(1);
const LOOKAHEAD_RETRY_INTERVAL: Duration = Duration::from_micros(100);
const LOOKAHEAD_MAX_WAIT: Duration = Duration::from_millis(100);
static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

/// Maximum number of generations Denial may retain for one output stream.
///
/// The compositor owns the scanning generation. Volition may own exactly one
/// successor, either sleeping until its target or submitted to DRM awaiting
/// page-flip completion.
pub const MAX_IN_FLIGHT_COMMITS_PER_STREAM: usize = 1;

fn next_instance() -> u64 {
    loop {
        let instance = NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed);
        if instance != 0 {
            return instance;
        }
    }
}

/// Atomic properties required to move one primary plane to a framebuffer.
#[derive(Clone, Copy, Debug)]
pub struct PlaneProperties {
    pub framebuffer: property::Handle,
    pub source_x: property::Handle,
    pub source_y: property::Handle,
    pub source_width: property::Handle,
    pub source_height: property::Handle,
    pub rotation: Option<(property::Handle, u64)>,
    pub in_fence_fd: Option<property::Handle>,
}

/// One KMS cursor or overlay plane, using SRC rectangles in 16.16 and CRTC in pixels.
#[derive(Clone, Copy, Debug)]
pub struct CursorPlane {
    pub object: plane::Handle,
    /// FB_ID, CRTC_ID, SRC_X/Y/W/H, CRTC_X/Y/W/H.
    pub properties: [property::Handle; 10],
    /// Optional `IN_FENCE_FD` property on this plane (used for freshly rendered overlays).
    pub in_fence_fd: Option<property::Handle>,
}

impl CursorPlane {
    /// Whether this plane can wait on an explicit `IN_FENCE_FD` in KMS.
    pub const fn takes_in_fence(&self) -> bool {
        self.in_fence_fd.is_some()
    }
}

#[derive(Clone, Debug)]
pub struct CursorCommit {
    pub plane: CursorPlane,
    pub values: [u64; 10],
    /// Optional GPU completion fence for this plane's framebuffer (`IN_FENCE_FD`).
    pub in_fence: Option<Arc<OwnedFd>>,
}

impl CursorCommit {
    pub fn apply(&self, drm: BorrowedFd<'_>, flags: AtomicCommitFlags) -> io::Result<()> {
        let mut objects = [self.plane.object.into()];
        let mut properties = self.plane.properties.map(u32::from);
        let mut values = self.values;
        drm_mode::atomic_commit(
            drm,
            flags.bits(),
            &mut objects,
            &mut [10],
            &mut properties,
            &mut values,
        )
    }
}

/// Reusable atomic state for one output plane.
///
/// DRM copies these fixed arrays during each ioctl. A request can therefore
/// be retained by Denial and cloned into a Volition lookahead job.
#[derive(Clone, Debug)]
pub struct PlaneCommit {
    objects: [u32; MAX_OBJECTS],
    property_counts: [u32; MAX_OBJECTS],
    properties: [u32; MAX_REQUEST_PROPERTIES],
    values: [u64; MAX_REQUEST_PROPERTIES],
    property_count: usize,
    fence_index: Option<usize>,
    /// Per-plane `(value_index, fence)` entries for `IN_FENCE_FD`: slot 0 is
    /// the primary plane and each added cursor/overlay plane occupies its own
    /// slot. Descriptors stay open with the request until its ioctl completes.
    plane_in_fences: [Option<(usize, Arc<OwnedFd>)>; MAX_PLANES],
    /// A refusal reports `Event::CursorRejected` rather than failing: the
    /// commit carries something the compositor can show without (a direct
    /// frame's buffers).
    optional: bool,
    /// True when the commit includes a cursor or overlay plane with a non-zero
    /// framebuffer (`with_cursor`), distinguishing active plane updates from a
    /// CRTC-only `MODE_ID` refresh switch (`with_mode`).
    has_cursor_or_overlay: bool,
}

impl PlaneCommit {
    pub fn new(plane: plane::Handle, properties: PlaneProperties, source: PixelRect) -> Self {
        let plane: RawResourceHandle = plane.into();
        let mut request = Self {
            objects: [u32::from(plane), 0, 0, 0],
            property_counts: [0; MAX_OBJECTS],
            properties: [0; MAX_REQUEST_PROPERTIES],
            values: [0; MAX_REQUEST_PROPERTIES],
            property_count: 0,
            fence_index: None,
            plane_in_fences: [const { None }; MAX_PLANES],
            optional: false,
            has_cursor_or_overlay: false,
        };
        request.push(properties.framebuffer, 0);
        request.push(properties.source_x, u64::from(source.x) << 16);
        request.push(properties.source_y, u64::from(source.y) << 16);
        request.push(properties.source_width, u64::from(source.width) << 16);
        request.push(properties.source_height, u64::from(source.height) << 16);
        if let Some((property, value)) = properties.rotation {
            request.push(property, value);
        }
        if let Some(property) = properties.in_fence_fd {
            request.fence_index = Some(request.property_count);
            request.push(property, u64::MAX);
        }
        request.property_counts[0] =
            u32::try_from(request.property_count).expect("atomic plane property count fits u32");
        request
    }

    fn push(&mut self, property: property::Handle, value: u64) {
        debug_assert!(self.property_count < MAX_ATOMIC_PLANE_PROPERTIES);
        self.properties[self.property_count] = u32::from(property);
        self.values[self.property_count] = value;
        self.property_count += 1;
    }

    /// The planes the request names.
    fn planes(&self) -> usize {
        self.property_counts
            .iter()
            .take_while(|&&count| count != 0)
            .count()
    }

    /// The request with the primary plane showing `source` (SRC_X, SRC_Y,
    /// SRC_W, SRC_H in 16.16) of its framebuffer, and `extra` properties of
    /// that plane set (a YCbCr buffer's `COLOR_ENCODING` and `COLOR_RANGE`).
    /// Before any other plane is added.
    pub fn with_primary(&self, source: [u64; 4], extra: &[(property::Handle, u64)]) -> Self {
        assert_eq!(
            self.planes(),
            1,
            "the primary plane's properties come first"
        );
        let mut request = self.clone();
        request.values[1..5].copy_from_slice(&source);
        for &(property, value) in extra {
            request.push(property, value);
        }
        request.property_counts[0] =
            u32::try_from(request.property_count).expect("atomic plane property count fits u32");
        request
    }

    /// The request with `cursor` (any cursor or overlay plane of ten standard
    /// properties plus optional `IN_FENCE_FD`) added as its next plane.
    pub fn with_cursor(&self, cursor: CursorCommit) -> Self {
        let mut request = self.clone();
        let slot = request.planes();
        assert!(
            slot < MAX_PLANES,
            "an atomic request names at most {MAX_PLANES} planes"
        );
        request.objects[slot] = cursor.plane.object.into();
        let end = request.property_count + 10;
        request.properties[request.property_count..end]
            .copy_from_slice(&cursor.plane.properties.map(u32::from));
        request.values[request.property_count..end].copy_from_slice(&cursor.values);
        if let Some(in_fence_fd) = cursor.plane.in_fence_fd {
            request.properties[end] = u32::from(in_fence_fd);
            request.values[end] = u64::MAX;
            request.property_counts[slot] = 11;
            request.property_count = end + 1;
            if let Some(fence) = cursor.in_fence {
                request.plane_in_fences[slot] = Some((end, fence));
            }
        } else {
            request.property_counts[slot] = 10;
            request.property_count = end;
        }
        request.has_cursor_or_overlay |= cursor.values[0] != 0;
        request
    }

    /// The request with the CRTC switched to the mode in property blob
    /// `blob`, after every plane: a refresh that differs from the mode on
    /// screen only in the vertical blank, which the driver applies with the
    /// flip, without a modeset (no `ALLOW_MODESET` is ever sent).
    pub fn with_mode(&self, crtc: RawResourceHandle, mode_id: property::Handle, blob: u64) -> Self {
        let mut request = self.clone();
        let slot = request.planes();
        request.objects[slot] = u32::from(crtc);
        request.property_counts[slot] = 1;
        request.properties[request.property_count] = u32::from(mode_id);
        request.values[request.property_count] = blob;
        request.property_count += 1;
        request
    }

    /// The request with the primary plane's flip waiting for `fence`, where
    /// the plane takes one (`IN_FENCE_FD`); without, its buffer must be
    /// finished already.
    pub fn with_in_fence(mut self, fence: Arc<OwnedFd>) -> Self {
        if let Some(index) = self.fence_index {
            self.plane_in_fences[0] = Some((index, fence));
        }
        self
    }

    /// IN_FENCE_FD's value for plane `slot`: the fence's descriptor, or -1 (it is signed).
    #[cfg(test)]
    fn plane_in_fence_value(&self, slot: usize) -> u64 {
        use std::os::fd::AsRawFd;
        self.plane_in_fences
            .get(slot)
            .and_then(Option::as_ref)
            .map_or(u64::MAX, |(_, fence)| fence.as_raw_fd() as u64)
    }

    /// IN_FENCE_FD's value for the primary plane: the fence's descriptor, or -1 (it is signed).
    #[cfg(test)]
    fn in_fence_value(&self) -> u64 {
        self.plane_in_fence_value(0)
    }

    fn clear_in_fence_values(&mut self) {
        if let Some(index) = self.fence_index {
            self.values[index] = u64::MAX;
        }
        for (index, _) in self.plane_in_fences.iter().flatten() {
            self.values[*index] = u64::MAX;
        }
    }

    fn prepare_submit_values(&mut self, framebuffer: framebuffer::Handle) {
        use std::os::fd::AsRawFd;
        self.values[0] = u64::from(u32::from(framebuffer));
        if let Some(index) = self.fence_index {
            self.values[index] = u64::MAX;
        }
        for (index, fence) in self.plane_in_fences.iter().flatten() {
            self.values[*index] = fence.as_raw_fd() as u64;
        }
    }

    /// Whether the primary plane's flip can wait for a fence.
    pub const fn takes_in_fence(&self) -> bool {
        self.fence_index.is_some()
    }

    pub fn optional(mut self) -> Self {
        self.optional = true;
        self
    }

    /// Whether a non-retryable KMS rejection should be reported as
    /// `Event::CursorRejected` (optional direct-scanout or active cursor or
    /// overlay plane) rather than a primary/mode KMS failure.
    const fn is_optional_or_cursor_rejection(&self) -> bool {
        self.optional || self.has_cursor_or_overlay
    }

    /// Shows `framebuffer` again outside the lookahead, with a cursor
    /// update when given, nonblocking and without a page-flip event, so no
    /// stream sees a completion. On a variable refresh panel this is a flip:
    /// the panel refreshes now, where a cursor-only commit waits for the
    /// panel's next refresh. The caller sends it only while its stream has
    /// no commit in Volition; a later commit that finds it pending retries.
    pub fn refresh(
        &self,
        drm: BorrowedFd<'_>,
        framebuffer: framebuffer::Handle,
        cursor: Option<CursorCommit>,
    ) -> io::Result<()> {
        let mut request = match cursor {
            Some(cursor) => self.with_cursor(cursor),
            None => self.clone(),
        };
        request.values[0] = u64::from(u32::from(framebuffer));
        request.clear_in_fence_values();
        let planes = request.planes();
        let count = request.property_count;
        drm_mode::atomic_commit(
            drm,
            AtomicCommitFlags::NONBLOCK.bits(),
            &mut request.objects[..planes],
            &mut request.property_counts[..planes],
            &mut request.properties[..count],
            &mut request.values[..count],
        )
    }

    /// Whether KMS would take the request with `framebuffer` on the primary
    /// plane (`TEST_ONLY`, never `ALLOW_MODESET`).
    pub fn test(&self, drm: BorrowedFd<'_>, framebuffer: framebuffer::Handle) -> io::Result<()> {
        let mut request = self.clone();
        request.values[0] = u64::from(u32::from(framebuffer));
        request.clear_in_fence_values();
        let objects = request.planes();
        let count = request.property_count;
        drm_mode::atomic_commit(
            drm,
            AtomicCommitFlags::TEST_ONLY.bits(),
            &mut request.objects[..objects],
            &mut request.property_counts[..objects],
            &mut request.properties[..count],
            &mut request.values[..count],
        )
    }

    /// Whether every `IN_FENCE_FD` carried by this commit has already signaled
    /// (or the commit carries none).
    fn in_fences_signaled(&self) -> bool {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        let mut fds = Vec::with_capacity(MAX_PLANES);
        for (_, fence) in self.plane_in_fences.iter().flatten() {
            fds.push(PollFd::new(fence, PollFlags::IN));
        }
        if fds.is_empty() {
            return true;
        }
        let zero = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let Ok(ready) = poll(&mut fds, Some(&zero)) else {
            return false;
        };
        ready == fds.len()
            && fds.iter().all(|pfd| {
                let revents = pfd.revents();
                revents.contains(PollFlags::IN)
                    && !revents.intersects(PollFlags::ERR | PollFlags::NVAL)
            })
    }

    fn submit(&mut self, drm: BorrowedFd<'_>, framebuffer: framebuffer::Handle) -> io::Result<()> {
        self.prepare_submit_values(framebuffer);
        let objects = self.planes();
        drm_mode::atomic_commit(
            drm,
            commit_flags().bits(),
            &mut self.objects[..objects],
            &mut self.property_counts[..objects],
            &mut self.properties[..self.property_count],
            &mut self.values[..self.property_count],
        )
    }
}

fn commit_flags() -> AtomicCommitFlags {
    // A synchronous atomic ioctl can sleep uninterruptibly while waiting for
    // a preceding commit. Volition approaches the caller-selected edge in
    // userspace and retries a bounded nonblocking ioctl instead.
    AtomicCommitFlags::PAGE_FLIP_EVENT | AtomicCommitFlags::NONBLOCK
}

/// Identifies one commit in the compositor-owned presentation streams.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommitId {
    pub stream: usize,
    pub frame: usize,
}

/// Result of attempting to enter the lookahead scheduler without blocking Denial.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[must_use]
pub enum Submission {
    Queued,
    Backpressured,
}

/// An asynchronous failure reported by the Volition commit scheduler.
#[derive(Debug)]
pub struct Failure {
    instance: u64,
    commit: CommitId,
    source: io::Error,
}

impl Failure {
    pub const fn commit(&self) -> CommitId {
        self.commit
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Volition lookahead failed for stream {} frame {}: {}",
            self.commit.stream, self.commit.frame, self.source
        )
    }
}

impl std::error::Error for Failure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Completion of the asynchronous part of a Volition lookahead submission.
#[derive(Debug)]
pub enum Event {
    Submitted {
        instance: u64,
        commit: CommitId,
        submitted_at: Instant,
        /// True when every `IN_FENCE_FD` on the commit had already signaled
        /// before the atomic ioctl entered KMS (or the commit carried none).
        in_fences_ready: bool,
    },
    /// A transient kernel refusal outlived Volition's short scheduling window.
    /// The compositor must rebuild its KMS ownership instead of treating this
    /// display backpressure as a process-fatal error.
    CursorRejected(Failure),
    Stalled(Failure),
    Failed(Failure),
}

impl Event {
    pub const fn commit(&self) -> CommitId {
        match self {
            Self::Submitted { commit, .. } => *commit,
            Self::CursorRejected(failure) | Self::Stalled(failure) | Self::Failed(failure) => {
                failure.commit
            }
        }
    }

    const fn instance(&self) -> u64 {
        match self {
            Self::Submitted { instance, .. } => *instance,
            Self::CursorRejected(failure) | Self::Stalled(failure) | Self::Failed(failure) => {
                failure.instance
            }
        }
    }
}

struct CommitJob {
    instance: u64,
    commit: CommitId,
    request: PlaneCommit,
    framebuffer: framebuffer::Handle,
    not_before: Instant,
}

type EventReporter = Arc<dyn Fn(Event) + Send + Sync + 'static>;

struct ScheduledCommit {
    job: CommitJob,
    ready_at: Instant,
    expires_at: Option<Instant>,
    order: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LookaheadFailureDisposition {
    Retry,
    Recover,
    Fail,
}

impl PartialEq for ScheduledCommit {
    fn eq(&self, other: &Self) -> bool {
        self.ready_at == other.ready_at && self.order == other.order
    }
}

impl Eq for ScheduledCommit {}

impl PartialOrd for ScheduledCommit {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

impl Ord for ScheduledCommit {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        schedule_order(self.ready_at, self.order, other.ready_at, other.order)
    }
}

fn schedule_order(
    left_ready_at: Instant,
    left_order: u64,
    right_ready_at: Instant,
    right_order: u64,
) -> CmpOrdering {
    // BinaryHeap is a max-heap. Reverse the keys so the earliest deadline and
    // then the oldest arrival are serviced first.
    right_ready_at
        .cmp(&left_ready_at)
        .then_with(|| right_order.cmp(&left_order))
}

struct CommitScheduler {
    jobs: Option<SyncSender<CommitJob>>,
    cancelled: Arc<AtomicBool>,
    pending: Arc<AtomicUsize>,
    capacity: usize,
    worker: Option<thread::JoinHandle<()>>,
}

impl CommitScheduler {
    fn start(
        drm: OwnedFd,
        initialize_thread: fn(),
        report_event: EventReporter,
        capacity: usize,
    ) -> io::Result<Self> {
        if capacity == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Volition lookahead capacity must be non-zero",
            ));
        }
        let (jobs, receiver) = sync_channel::<CommitJob>(capacity);
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let pending = Arc::new(AtomicUsize::new(0));
        let worker_pending = Arc::clone(&pending);
        let worker = thread::Builder::new()
            .name("volition-kms".into())
            .spawn(move || {
                initialize_thread();
                run_scheduler(
                    drm,
                    receiver,
                    &worker_cancelled,
                    &worker_pending,
                    &report_event,
                );
            })?;
        Ok(Self {
            jobs: Some(jobs),
            cancelled,
            pending,
            capacity,
            worker: Some(worker),
        })
    }

    fn try_submit(&self, job: CommitJob) -> io::Result<Submission> {
        let Some(jobs) = self.jobs.as_ref() else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "Volition KMS commit scheduler is shut down",
            ));
        };
        if self
            .pending
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |pending| {
                (pending < self.capacity).then_some(pending + 1)
            })
            .is_err()
        {
            return Ok(Submission::Backpressured);
        }
        match jobs.try_send(job) {
            Ok(()) => Ok(Submission::Queued),
            Err(TrySendError::Full(_)) => {
                self.pending.fetch_sub(1, Ordering::AcqRel);
                Ok(Submission::Backpressured)
            }
            Err(TrySendError::Disconnected(_)) => {
                self.pending.fetch_sub(1, Ordering::AcqRel);
                Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "Volition KMS commit scheduler exited unexpectedly",
                ))
            }
        }
    }

    fn shutdown(&mut self) {
        if self.worker.is_none() {
            return;
        }
        self.cancelled.store(true, Ordering::Release);
        self.jobs.take();
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

impl Drop for CommitScheduler {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn schedule_job(queue: &mut BinaryHeap<ScheduledCommit>, order: &mut u64, job: CommitJob) {
    queue.push(ScheduledCommit {
        ready_at: job.not_before,
        job,
        expires_at: None,
        order: *order,
    });
    *order = order.wrapping_add(1);
}

fn drain_jobs(
    receiver: &Receiver<CommitJob>,
    queue: &mut BinaryHeap<ScheduledCommit>,
    order: &mut u64,
) -> bool {
    loop {
        match receiver.try_recv() {
            Ok(job) => schedule_job(queue, order, job),
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return false,
        }
    }
}

fn finish_job(pending: &AtomicUsize, report_event: &EventReporter, event: Event) {
    let previous = pending.fetch_sub(1, Ordering::AcqRel);
    debug_assert!(previous > 0);
    report_event(event);
}

fn run_scheduler(
    drm: OwnedFd,
    receiver: Receiver<CommitJob>,
    cancelled: &AtomicBool,
    pending: &AtomicUsize,
    report_event: &EventReporter,
) {
    // Tighten Linux timer slack to 1 ns so pre-vblank commit pacing wakes on
    // time instead of absorbing up to 1 ms of timer-coalescing jitter while
    // the UI and GPU threads are busy.
    #[cfg(target_os = "linux")]
    let _ = rustix::thread::set_current_timer_slack(std::num::NonZeroU64::new(1));

    let mut queue = BinaryHeap::new();
    let mut order = 0_u64;
    let mut connected = true;

    while !cancelled.load(Ordering::Acquire) {
        if connected {
            connected = drain_jobs(&receiver, &mut queue, &mut order);
        }

        let Some(next_ready_at) = queue.peek().map(|scheduled| scheduled.ready_at) else {
            if !connected {
                return;
            }
            match receiver.recv() {
                Ok(job) => schedule_job(&mut queue, &mut order, job),
                Err(_) => return,
            }
            continue;
        };

        let now = Instant::now();
        if now < next_ready_at && connected {
            match receiver.recv_timeout(next_ready_at.saturating_duration_since(now)) {
                Ok(job) => schedule_job(&mut queue, &mut order, job),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => connected = false,
            }
            continue;
        }
        if now < next_ready_at {
            thread::park_timeout(next_ready_at.saturating_duration_since(now));
            continue;
        }

        let mut scheduled = queue.pop().expect("peeked Volition commit");
        let attempted_at = Instant::now();
        let expires_at = *scheduled
            .expires_at
            .get_or_insert(attempted_at + LOOKAHEAD_MAX_WAIT);
        let in_fences_ready = scheduled.job.request.in_fences_signaled();
        match scheduled
            .job
            .request
            .submit(drm.as_fd(), scheduled.job.framebuffer)
        {
            Ok(()) => finish_job(
                pending,
                report_event,
                Event::Submitted {
                    instance: scheduled.job.instance,
                    commit: scheduled.job.commit,
                    submitted_at: Instant::now(),
                    in_fences_ready,
                },
            ),
            Err(source)
                if scheduled.job.request.is_optional_or_cursor_rejection()
                    && !is_retryable_lookahead_error(&source) =>
            {
                finish_job(
                    pending,
                    report_event,
                    Event::CursorRejected(Failure {
                        instance: scheduled.job.instance,
                        commit: scheduled.job.commit,
                        source,
                    }),
                )
            }
            Err(source) => match lookahead_failure_disposition(&source, attempted_at, expires_at) {
                LookaheadFailureDisposition::Retry => {
                    // Reinsert instead of retrying in place. Another output whose
                    // edge is already due can then enter KMS before this busy
                    // stream's next attempt.
                    scheduled.ready_at = attempted_at + LOOKAHEAD_RETRY_INTERVAL;
                    queue.push(scheduled);
                }
                LookaheadFailureDisposition::Recover => finish_job(
                    pending,
                    report_event,
                    Event::Stalled(Failure {
                        instance: scheduled.job.instance,
                        commit: scheduled.job.commit,
                        source,
                    }),
                ),
                LookaheadFailureDisposition::Fail => finish_job(
                    pending,
                    report_event,
                    Event::Failed(Failure {
                        instance: scheduled.job.instance,
                        commit: scheduled.job.commit,
                        source,
                    }),
                ),
            },
        }
    }
}

fn lookahead_failure_disposition(
    error: &io::Error,
    attempted_at: Instant,
    expires_at: Instant,
) -> LookaheadFailureDisposition {
    if is_retryable_lookahead_error(error) && attempted_at < expires_at {
        LookaheadFailureDisposition::Retry
    } else if is_retryable_lookahead_error(error) || is_recoverable_kms_error(error) {
        LookaheadFailureDisposition::Recover
    } else {
        LookaheadFailureDisposition::Fail
    }
}

fn is_retryable_lookahead_error(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::EBUSY | libc::EAGAIN | libc::EINTR)
    )
}

/// Atomic KMS can reject a previously valid plane request when a connector is
/// link-training, a DRM object was replaced, the device reset, or libseat is
/// transferring mastership. Rebuilding the compositor-owned KMS state is the
/// correct boundary for these failures; aborting the graphical session is not.
fn is_recoverable_kms_error(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(
            libc::EACCES
                | libc::EPERM
                | libc::EINVAL
                | libc::ENOENT
                | libc::ENODEV
                | libc::EIO
                | libc::ETIMEDOUT
        )
    )
}

fn lookahead_not_before(
    presentation_target: Instant,
    now: Instant,
    submit_lead: Duration,
) -> Instant {
    presentation_target
        .checked_sub(submit_lead)
        .unwrap_or(now)
        .max(now)
}

/// Ordered atomic-KMS presentation engine used by Denial.
pub struct Volition {
    instance: u64,
    scheduler: CommitScheduler,
}

impl Volition {
    /// Creates one Volition instance for one DRM device.
    ///
    /// `initialize_thread` applies the host compositor's scheduling policy.
    /// `report_event` runs on the Volition thread after the submission call
    /// has returned. It must wake the owner for `Stalled` and `Failed`.
    /// `Submitted` may wait for the owner's next wake when the owner
    /// acknowledges it before handling that commit's page flip.
    pub fn new<F>(
        drm: BorrowedFd<'_>,
        lookahead_capacity: usize,
        initialize_thread: fn(),
        report_event: F,
    ) -> io::Result<Self>
    where
        F: Fn(Event) + Send + Sync + 'static,
    {
        let report_event: EventReporter = Arc::new(report_event);
        let scheduler = CommitScheduler::start(
            drm.try_clone_to_owned()?,
            initialize_thread,
            report_event,
            lookahead_capacity,
        )?;
        Ok(Self {
            instance: next_instance(),
            scheduler,
        })
    }

    /// Queues a render-complete generation for the compositor-selected edge.
    ///
    /// The caller must observe the frame's render fence before invoking this
    /// method. Volition approaches the caller's presentation target on a
    /// single deadline scheduler, then retries a nonblocking atomic ioctl
    /// until DRM accepts the generation. Retryable work is reinserted so a
    /// busy output cannot hold another output behind it. This preserves
    /// edge-adjacent submission without allowing a kernel wait to pin the
    /// compositor during shutdown.
    pub fn submit_for_target(
        &mut self,
        commit: CommitId,
        request: &PlaneCommit,
        framebuffer: framebuffer::Handle,
        presentation_target: Instant,
    ) -> io::Result<Submission> {
        self.submit_for_target_with_lead(
            commit,
            request,
            framebuffer,
            presentation_target,
            LOOKAHEAD_SUBMIT_LEAD,
        )
    }

    /// Queues the same target with a driver/output-specific latch lead.
    ///
    /// This changes only when the ioctl may start, never the selected target
    /// or commit identity. The caller must bound the lead within its output
    /// period so the request cannot latch an earlier physical opportunity.
    pub fn submit_for_target_with_lead(
        &mut self,
        commit: CommitId,
        request: &PlaneCommit,
        framebuffer: framebuffer::Handle,
        presentation_target: Instant,
        submit_lead: Duration,
    ) -> io::Result<Submission> {
        let not_before = lookahead_not_before(presentation_target, Instant::now(), submit_lead);
        self.scheduler.try_submit(CommitJob {
            instance: self.instance,
            commit,
            request: request.clone(),
            framebuffer,
            not_before,
        })
    }

    /// Distinguishes this instance from workers retiring after an old display
    /// topology has already been replaced.
    pub const fn owns(&self, event: &Event) -> bool {
        event.instance() == self.instance
    }

    /// Cancels queued lookahead work and joins the KMS scheduler. Every ioctl
    /// issued by a worker is nonblocking, so this operation is bounded.
    pub fn shutdown(&mut self) {
        self.scheduler.shutdown();
    }
}

impl Drop for Volition {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod submit_lead_tests {
    use super::*;

    #[test]
    fn cursor_handoffs_preserve_the_primary_plane_properties_and_fence() {
        use smithay::reexports::drm::control::from_u32;
        let property = |n| from_u32(n).unwrap();
        let primary = PlaneCommit::new(
            from_u32(1).unwrap(),
            PlaneProperties {
                framebuffer: property(2),
                source_x: property(3),
                source_y: property(4),
                source_width: property(5),
                source_height: property(6),
                rotation: Some((property(7), 1)),
                in_fence_fd: Some(property(8)),
            },
            PixelRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1200,
            },
        );
        let plane = CursorPlane {
            object: from_u32(9).unwrap(),
            properties: std::array::from_fn(|i| property(10 + i as u32)),
            in_fence_fd: None,
        };
        // Enable and disable must both be part of the same primary commit.
        for values in [
            [88, 77, 0, 0, 64 << 16, 64 << 16, (-2i64) as u64, 34, 64, 64],
            [0; 10],
        ] {
            let joined = primary.with_cursor(CursorCommit {
                plane,
                values,
                in_fence: None,
            });
            assert_eq!(joined.objects, [1, 9, 0, 0]);
            assert_eq!(joined.property_counts, [7, 10, 0, 0]);
            assert_eq!(joined.property_count, 17);
            assert_eq!(joined.fence_index, primary.fence_index);
            assert_eq!(&joined.values[..7], &primary.values[..7]);
            assert_eq!(&joined.values[7..17], &values);
            assert_eq!(primary.property_counts, [7, 0, 0, 0]);
            let both = joined.with_cursor(CursorCommit {
                plane,
                values,
                in_fence: None,
            });
            assert_eq!(both.property_counts, [7, 10, 10, 0]);
            assert_eq!(both.planes(), 3);
        }

        // A YCbCr direct frame: its source and colour on the primary plane,
        // the overlay after it.
        let colour = [(property(20), 1), (property(21), 0)];
        let video = primary.with_primary([5 << 16, 0, 579 << 16, 1280 << 16], &colour);
        assert_eq!(video.property_counts, [9, 0, 0, 0]);
        assert_eq!(&video.values[1..5], &[5 << 16, 0, 579 << 16, 1280 << 16]);
        assert_eq!(&video.properties[7..9], &[20, 21]);
        assert_eq!(video.fence_index, primary.fence_index);
        let values = [0; 10];
        let joined = video.with_cursor(CursorCommit {
            plane,
            values,
            in_fence: None,
        });
        assert_eq!(joined.property_counts, [9, 10, 0, 0]);
        assert_eq!(joined.property_count, 19);
        assert_eq!(primary.values[1..5], [0, 0, 1920 << 16, 1200 << 16]);
    }

    #[test]
    fn a_latched_client_fence_rides_on_the_primary_plane_only_where_it_takes_one() {
        use smithay::reexports::drm::control::from_u32;
        let property = |n| from_u32(n).unwrap();
        let properties = |in_fence_fd| PlaneProperties {
            framebuffer: property(2),
            source_x: property(3),
            source_y: property(4),
            source_width: property(5),
            source_height: property(6),
            rotation: None,
            in_fence_fd,
        };
        let rect = PixelRect {
            x: 0,
            y: 0,
            width: 1216,
            height: 2688,
        };
        let fence = Arc::new(OwnedFd::from(std::fs::File::open("/dev/null").unwrap()));
        let primary = PlaneCommit::new(from_u32(1).unwrap(), properties(Some(property(8))), rect);
        assert!(primary.takes_in_fence());
        assert_eq!(primary.in_fence_value(), u64::MAX);
        let latched = primary
            .with_primary([0, 0, 1080 << 16, 2386 << 16], &[])
            .with_in_fence(Arc::clone(&fence));
        {
            use std::os::fd::AsRawFd;
            assert_eq!(latched.in_fence_value(), fence.as_raw_fd() as u64);
        }
        // An overlay joined after keeps the primary plane's fence.
        let plane = CursorPlane {
            object: from_u32(9).unwrap(),
            properties: std::array::from_fn(|i| property(10 + i as u32)),
            in_fence_fd: None,
        };
        let joined = latched.with_cursor(CursorCommit {
            plane,
            values: [0; 10],
            in_fence: None,
        });
        assert_eq!(joined.in_fence_value(), latched.in_fence_value());
        // A plane without IN_FENCE_FD never carries one.
        let bare = PlaneCommit::new(from_u32(1).unwrap(), properties(None), rect);
        assert!(!bare.takes_in_fence());
        assert_eq!(bare.with_in_fence(fence).in_fence_value(), u64::MAX);
    }

    #[test]
    fn overlay_plane_carries_its_own_in_fence_alongside_primary_client_fence() {
        use smithay::reexports::drm::control::from_u32;
        use std::os::fd::AsRawFd;

        let property = |n| from_u32(n).unwrap();
        let primary = PlaneCommit::new(
            from_u32(1).unwrap(),
            PlaneProperties {
                framebuffer: property(2),
                source_x: property(3),
                source_y: property(4),
                source_width: property(5),
                source_height: property(6),
                rotation: Some((property(7), 1)),
                in_fence_fd: Some(property(8)),
            },
            PixelRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
        );
        let client_fence = Arc::new(OwnedFd::from(std::fs::File::open("/dev/null").unwrap()));
        let overlay_fence = Arc::new(OwnedFd::from(std::fs::File::open("/dev/null").unwrap()));
        let cursor_plane = CursorPlane {
            object: from_u32(9).unwrap(),
            properties: std::array::from_fn(|i| property(10 + i as u32)),
            in_fence_fd: Some(property(20)),
        };
        let overlay_plane = CursorPlane {
            object: from_u32(29).unwrap(),
            properties: std::array::from_fn(|i| property(30 + i as u32)),
            in_fence_fd: Some(property(40)),
        };
        assert!(overlay_plane.takes_in_fence());

        // Worst-case property packing: YCbCr primary (9) + fenced cursor (11) +
        // fenced overlay (11) + CRTC MODE_ID (1) == MAX_REQUEST_PROPERTIES (32).
        let colour = [(property(50), 1), (property(51), 0)];
        let overlay_values = [99, 77, 0, 0, 1920 << 16, 128 << 16, 0, 0, 1920, 128];
        let mut commit = primary
            .with_primary([0, 0, 1920 << 16, 1080 << 16], &colour)
            .with_cursor(CursorCommit {
                plane: cursor_plane,
                values: [0; 10],
                in_fence: None,
            })
            .with_cursor(CursorCommit {
                plane: overlay_plane,
                values: overlay_values,
                in_fence: Some(Arc::clone(&overlay_fence)),
            })
            .with_in_fence(Arc::clone(&client_fence))
            .with_mode(from_u32(60).unwrap(), property(61), 42);

        assert_eq!(commit.property_counts, [9, 11, 11, 1]);
        assert_eq!(commit.property_count, MAX_REQUEST_PROPERTIES);
        assert_eq!(commit.in_fence_value(), client_fence.as_raw_fd() as u64);
        assert_eq!(commit.plane_in_fence_value(1), u64::MAX);
        assert_eq!(
            commit.plane_in_fence_value(2),
            overlay_fence.as_raw_fd() as u64
        );
        // Slot 2's IN_FENCE_FD property sits at index 9 + 11 + 10 = 30.
        assert_eq!(commit.properties[6], 8);
        assert_eq!(commit.properties[19], 20);
        assert_eq!(commit.properties[30], 40);

        // Before submit preparation, IN_FENCE_FD values are sentinel -1.
        assert_eq!(commit.values[6], u64::MAX);
        assert_eq!(commit.values[19], u64::MAX);
        assert_eq!(commit.values[30], u64::MAX);

        // Submit preparation populates each plane's independent fence fd.
        commit.prepare_submit_values(from_u32(555).unwrap());
        assert_eq!(commit.values[0], 555);
        assert_eq!(commit.values[6], client_fence.as_raw_fd() as u64);
        assert_eq!(commit.values[19], u64::MAX);
        assert_eq!(commit.values[30], overlay_fence.as_raw_fd() as u64);

        // test()/refresh() reset all IN_FENCE_FD values back to -1.
        commit.clear_in_fence_values();
        assert_eq!(commit.values[6], u64::MAX);
        assert_eq!(commit.values[19], u64::MAX);
        assert_eq!(commit.values[30], u64::MAX);

        // An overlay plane without IN_FENCE_FD ignores any supplied fence.
        let bare_overlay = CursorPlane {
            in_fence_fd: None,
            ..overlay_plane
        };
        assert!(!bare_overlay.takes_in_fence());
        let without_prop = primary.with_cursor(CursorCommit {
            plane: bare_overlay,
            values: overlay_values,
            in_fence: Some(overlay_fence),
        });
        assert_eq!(without_prop.property_counts, [7, 10, 0, 0]);
        assert_eq!(without_prop.plane_in_fence_value(1), u64::MAX);
    }

    #[test]
    fn configured_lead_controls_the_ioctl_not_before_time() {
        let now = Instant::now();
        let target = now + Duration::from_millis(8);
        assert_eq!(
            lookahead_not_before(target, now, Duration::from_millis(2)),
            now + Duration::from_millis(6)
        );
        assert_eq!(
            lookahead_not_before(target, now, Duration::from_millis(3)),
            now + Duration::from_millis(5)
        );
    }

    #[test]
    fn a_late_or_underflowed_submit_time_is_immediate() {
        let now = Instant::now();
        assert_eq!(
            lookahead_not_before(
                now - Duration::from_millis(1),
                now,
                Duration::from_millis(2)
            ),
            now
        );
        assert_eq!(lookahead_not_before(now, now, Duration::MAX), now);
    }

    #[test]
    fn mode_only_commit_is_not_classified_as_cursor_or_optional_rejection() {
        use smithay::reexports::drm::control::from_u32;
        let property = |n| from_u32(n).unwrap();
        let primary = PlaneCommit::new(
            from_u32(1).unwrap(),
            PlaneProperties {
                framebuffer: property(2),
                source_x: property(3),
                source_y: property(4),
                source_width: property(5),
                source_height: property(6),
                rotation: None,
                in_fence_fd: None,
            },
            PixelRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
        );
        assert!(!primary.is_optional_or_cursor_rejection());

        // Seamless refresh switch without a cursor or overlay places CRTC
        // MODE_ID at slot 1 (property_counts[1] == 1) with a non-zero blob id.
        let crtc = from_u32(30).unwrap();
        let mode_only = primary.with_mode(crtc, property(31), 42);
        assert_eq!(mode_only.property_counts[1], 1);
        assert!(!mode_only.is_optional_or_cursor_rejection());

        let cursor_plane = CursorPlane {
            object: from_u32(9).unwrap(),
            properties: std::array::from_fn(|i| property(10 + i as u32)),
            in_fence_fd: None,
        };
        let cursor_off = primary.with_cursor(CursorCommit {
            plane: cursor_plane,
            values: [0; 10],
            in_fence: None,
        });
        assert!(!cursor_off.is_optional_or_cursor_rejection());

        let cursor_on = primary.with_cursor(CursorCommit {
            plane: cursor_plane,
            values: [88, 77, 0, 0, 64 << 16, 64 << 16, 0, 0, 64, 64],
            in_fence: None,
        });
        assert!(cursor_on.is_optional_or_cursor_rejection());
        assert!(
            cursor_on
                .with_mode(crtc, property(31), 42)
                .is_optional_or_cursor_rejection()
        );
        assert!(primary.clone().optional().is_optional_or_cursor_rejection());
    }
}
