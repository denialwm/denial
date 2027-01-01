//! Zero-dependency raw Linux `io_uring` poller backend.
//!
//! Batches `add`/`modify`/`delete` operations in userspace and submits the net
//! delta directly through the mmap'd Submission Queue (SQ) ring in the single
//! `io_uring_enter` call performed by `wait()`, eliminating `epoll_ctl`
//! syscalls completely.

use std::collections::HashMap;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use crate::{Event, Events, PollMode, READ_FLAGS, WRITE_FLAGS, owned, source_key};

// Linux UAPI io_uring constants (x86_64 and aarch64 share identical values).
const IORING_SETUP_CQSIZE: u32 = 1 << 3;
const IORING_SETUP_R_DISABLED: u32 = 1 << 6;
const IORING_SETUP_SUBMIT_ALL: u32 = 1 << 7;
const IORING_SETUP_COOP_TASKRUN: u32 = 1 << 8;
const IORING_SETUP_TASKRUN_FLAG: u32 = 1 << 9;
const IORING_SETUP_SINGLE_ISSUER: u32 = 1 << 12;
const IORING_SETUP_DEFER_TASKRUN: u32 = 1 << 13;

const IORING_FEAT_SINGLE_MMAP: u32 = 1 << 0;
const IORING_FEAT_NODROP: u32 = 1 << 1;
const IORING_FEAT_EXT_ARG: u32 = 1 << 8;
const IORING_FEAT_CQE_SKIP: u32 = 1 << 11;
const IORING_FEAT_NO_IOWAIT: u32 = 1 << 17;

const IORING_OFF_SQ_RING: libc::off_t = 0;
const IORING_OFF_CQ_RING: libc::off_t = 0x0800_0000;
const IORING_OFF_SQES: libc::off_t = 0x1000_0000;

const IORING_SQ_CQ_OVERFLOW: u32 = 1 << 1;
const IORING_SQ_TASKRUN: u32 = 1 << 2;

const IORING_ENTER_GETEVENTS: u32 = 1 << 0;
const IORING_ENTER_EXT_ARG: u32 = 1 << 3;
/// Waiting for an event is idling, not waiting for a disk. Without it the
/// kernel counts every sleep here as I/O pressure and iowait (Linux 6.15+).
const IORING_ENTER_NO_IOWAIT: u32 = 1 << 7;

const IORING_REGISTER_ENABLE_RINGS: libc::c_uint = 12;

const IORING_OP_POLL_ADD: u8 = 6;
const IORING_OP_POLL_REMOVE: u8 = 7;

const IORING_POLL_ADD_MULTI: u32 = 1 << 0;
const IOSQE_CQE_SKIP_SUCCESS: u8 = 1 << 6;

const IORING_CQE_F_MORE: u32 = 1 << 1;

const SQ_ENTRIES: u32 = 256;
const CQ_ENTRIES: u32 = 1024;
const LOW_FD_LIMIT: usize = 4096;
/// The kernel adds its clock to a timeout in 64-bit nanoseconds. One near the
/// 292-year limit, such as `Duration::MAX`, wraps into the past and ends every
/// wait at once, so a wait this long goes without a timeout.
const ENDLESS_TIMEOUT: Duration = Duration::from_secs(100 * 365 * 24 * 60 * 60);

/// Reserved `user_data` tokens (never produced by `pack_token`).
const NOTIFY_USER_DATA: u64 = u64::MAX;
const CANCEL_USER_DATA: u64 = u64::MAX - 1;

#[repr(C)]
#[derive(Default)]
struct IoSqringOffsets {
    head: u32,
    tail: u32,
    ring_mask: u32,
    ring_entries: u32,
    flags: u32,
    dropped: u32,
    array: u32,
    resv1: u32,
    user_addr: u64,
}

#[repr(C)]
#[derive(Default)]
struct IoCqringOffsets {
    head: u32,
    tail: u32,
    ring_mask: u32,
    ring_entries: u32,
    overflow: u32,
    cqes: u32,
    flags: u32,
    resv1: u32,
    user_addr: u64,
}

#[repr(C)]
#[derive(Default)]
struct IoUringParams {
    sq_entries: u32,
    cq_entries: u32,
    flags: u32,
    sq_thread_cpu: u32,
    sq_thread_idle: u32,
    features: u32,
    wq_fd: u32,
    resv: [u32; 3],
    sq_off: IoSqringOffsets,
    cq_off: IoCqringOffsets,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct IoUringSqe {
    opcode: u8,
    flags: u8,
    ioprio: u16,
    fd: i32,
    off: u64,
    addr: u64,
    len: u32,
    op_flags: u32,
    user_data: u64,
    buf_index: u16,
    personality: u16,
    splice_fd_in: i32,
    addr3: u64,
    pad2: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct IoUringCqe {
    user_data: u64,
    res: i32,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct KernelTimespec {
    tv_sec: i64,
    tv_nsec: i64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct IoUringGeteventsArg {
    sigmask: u64,
    sigmask_sz: u32,
    min_wait_usec: u32,
    ts: u64,
}

const _: () = assert!(std::mem::size_of::<IoUringSqe>() == 64);
const _: () = assert!(std::mem::size_of::<IoUringCqe>() == 16);
const _: () = assert!(std::mem::size_of::<IoUringGeteventsArg>() == 24);

struct MmapRings {
    sq_ptr: *mut libc::c_void,
    sq_len: usize,
    cq_ptr: *mut libc::c_void,
    cq_len: usize,
    sqes_ptr: *mut IoUringSqe,
    sqes_len: usize,

    sq_head: *const AtomicU32,
    sq_tail: *const AtomicU32,
    sq_flags: *const AtomicU32,
    sq_mask: u32,
    sq_entries: u32,
    sq_tail_local: u32,

    cq_head: *const AtomicU32,
    cq_tail: *const AtomicU32,
    cq_mask: u32,
    cqes: *const IoUringCqe,
}

// SAFETY: `MmapRings` owns the process-local mmap'd ring regions exclusively
// behind `Mutex<RingState>` and is never shared unsynchronized across threads.
unsafe impl Send for MmapRings {}

impl MmapRings {
    fn map(ring_fd: RawFd, params: &IoUringParams) -> io::Result<Self> {
        let sq_len = params.sq_off.array as usize
            + (params.sq_entries as usize) * std::mem::size_of::<u32>();
        let cq_len_raw = params.cq_off.cqes as usize
            + (params.cq_entries as usize) * std::mem::size_of::<IoUringCqe>();
        let single_mmap = (params.features & IORING_FEAT_SINGLE_MMAP) != 0;
        let sq_map_len = if single_mmap {
            sq_len.max(cq_len_raw)
        } else {
            sq_len
        };

        let sq_ptr = mmap_ring(ring_fd, sq_map_len, IORING_OFF_SQ_RING)?;
        let (cq_ptr, cq_len) = if single_mmap {
            (sq_ptr, 0)
        } else {
            match mmap_ring(ring_fd, cq_len_raw, IORING_OFF_CQ_RING) {
                Ok(ptr) => (ptr, cq_len_raw),
                Err(err) => {
                    // SAFETY: `sq_ptr` was just returned by `mmap` with length `sq_map_len`.
                    unsafe { libc::munmap(sq_ptr, sq_map_len) };
                    return Err(err);
                }
            }
        };

        let sqes_len = (params.sq_entries as usize) * std::mem::size_of::<IoUringSqe>();
        let sqes_raw = match mmap_ring(ring_fd, sqes_len, IORING_OFF_SQES) {
            Ok(ptr) => ptr,
            Err(err) => {
                if cq_len > 0 {
                    // SAFETY: `cq_ptr` was returned by `mmap` with length `cq_len`.
                    unsafe { libc::munmap(cq_ptr, cq_len) };
                }
                // SAFETY: `sq_ptr` was returned by `mmap` with length `sq_map_len`.
                unsafe { libc::munmap(sq_ptr, sq_map_len) };
                return Err(err);
            }
        };

        // SAFETY: All kernel-reported offsets lie within the mapped SQ/CQ
        // regions and are properly aligned for u32 / IoUringCqe.
        let (sq_head, sq_tail, sq_flags, sq_mask, sq_array, cq_head, cq_tail, cq_mask, cqes) = unsafe {
            let sq_base = sq_ptr.cast::<u8>();
            let cq_base = cq_ptr.cast::<u8>();
            let sq_head = sq_base.add(params.sq_off.head as usize).cast::<AtomicU32>();
            let sq_tail = sq_base.add(params.sq_off.tail as usize).cast::<AtomicU32>();
            let sq_flags = sq_base.add(params.sq_off.flags as usize).cast::<AtomicU32>();
            let sq_mask = *sq_base
                .add(params.sq_off.ring_mask as usize)
                .cast::<u32>();
            let sq_array = sq_base.add(params.sq_off.array as usize).cast::<u32>();

            let cq_head = cq_base.add(params.cq_off.head as usize).cast::<AtomicU32>();
            let cq_tail = cq_base.add(params.cq_off.tail as usize).cast::<AtomicU32>();
            let cq_mask = *cq_base
                .add(params.cq_off.ring_mask as usize)
                .cast::<u32>();
            let cqes = cq_base
                .add(params.cq_off.cqes as usize)
                .cast::<IoUringCqe>();
            (
                sq_head, sq_tail, sq_flags, sq_mask, sq_array, cq_head, cq_tail, cq_mask, cqes,
            )
        };

        // Identity-map `sq_array` once so submissions never need to touch it.
        for i in 0..params.sq_entries {
            // SAFETY: `sq_array` has `params.sq_entries` u32 elements within `sq_ptr`.
            unsafe { *sq_array.add(i as usize) = i };
        }

        // SAFETY: `sq_tail` points into the freshly mapped SQ ring.
        let sq_tail_local = unsafe { (*sq_tail).load(Ordering::Relaxed) };

        Ok(Self {
            sq_ptr,
            sq_len: sq_map_len,
            cq_ptr,
            cq_len,
            sqes_ptr: sqes_raw.cast::<IoUringSqe>(),
            sqes_len,
            sq_head,
            sq_tail,
            sq_flags,
            sq_mask,
            sq_entries: params.sq_entries,
            sq_tail_local,
            cq_head,
            cq_tail,
            cq_mask,
            cqes,
        })
    }

    #[inline]
    fn push_sqe(&mut self, sqe: IoUringSqe) -> bool {
        // SAFETY: `sq_head` points into the live mapped SQ ring.
        let head = unsafe { (*self.sq_head).load(Ordering::Acquire) };
        if self.sq_tail_local.wrapping_sub(head) >= self.sq_entries {
            return false;
        }
        let idx = (self.sq_tail_local & self.sq_mask) as usize;
        // SAFETY: `idx < self.sq_entries` because `sq_mask == sq_entries - 1`.
        unsafe { *self.sqes_ptr.add(idx) = sqe };
        self.sq_tail_local = self.sq_tail_local.wrapping_add(1);
        true
    }

    #[inline]
    fn commit_sq(&self) -> u32 {
        // SAFETY: `sq_tail` points into the live mapped SQ ring.
        let published = unsafe { (*self.sq_tail).load(Ordering::Relaxed) };
        let to_submit = self.sq_tail_local.wrapping_sub(published);
        if to_submit > 0 {
            // SAFETY: `sq_tail` points into the live mapped SQ ring; Release
            // publishes all SQEs written into `sqes_ptr` before the kernel reads them.
            unsafe { (*self.sq_tail).store(self.sq_tail_local, Ordering::Release) };
        }
        to_submit
    }

    #[inline]
    fn cq_ready(&self) -> u32 {
        // SAFETY: `cq_head` and `cq_tail` point into the live mapped CQ ring.
        let head = unsafe { (*self.cq_head).load(Ordering::Relaxed) };
        // SAFETY: Acquire pairs with kernel's Release store to `cq_tail`.
        let tail = unsafe { (*self.cq_tail).load(Ordering::Acquire) };
        tail.wrapping_sub(head)
    }

    #[inline]
    fn needs_kernel_enter(&self) -> bool {
        // SAFETY: `sq_flags` points into the live mapped SQ ring.
        let flags = unsafe { (*self.sq_flags).load(Ordering::Acquire) };
        (flags & (IORING_SQ_TASKRUN | IORING_SQ_CQ_OVERFLOW)) != 0
    }
}

impl Drop for MmapRings {
    fn drop(&mut self) {
        if self.sqes_len > 0 {
            // SAFETY: `sqes_ptr` was mapped with `sqes_len`.
            unsafe { libc::munmap(self.sqes_ptr.cast(), self.sqes_len) };
        }
        if self.cq_len > 0 {
            // SAFETY: `cq_ptr` was separately mapped with `cq_len`.
            unsafe { libc::munmap(self.cq_ptr, self.cq_len) };
        }
        if self.sq_len > 0 {
            // SAFETY: `sq_ptr` was mapped with `sq_len`.
            unsafe { libc::munmap(self.sq_ptr, self.sq_len) };
        }
    }
}

#[derive(Clone, Copy)]
struct Entry {
    key: usize,
    events: u32,
    mode: PollMode,
    kernel_token: Option<u64>,
    desired_armed: bool,
    in_dirty: bool,
}

struct RingState {
    rings: MmapRings,
    cqe_skip: bool,
    taskrun_flag: bool,
    single_issuer: bool,
    ring_enabled: bool,
    owner_thread: Option<ThreadId>,
    notifier_armed: bool,
    next_gen: u32,
    low_entries: Vec<Option<Entry>>,
    high_entries: HashMap<RawFd, Entry>,
    dirty_fds: Vec<RawFd>,
    pending_cancels: Vec<u64>,
}

impl RingState {
    fn next_token(&mut self, fd: RawFd) -> u64 {
        let mut generation = self.next_gen;
        if generation == 0 || generation == u32::MAX {
            generation = 1;
        }
        self.next_gen = generation.wrapping_add(1);
        ((generation as u64) << 32) | (fd as u32 as u64)
    }

    #[inline]
    fn get_mut(&mut self, fd: RawFd) -> Option<&mut Entry> {
        let idx = usize::try_from(fd).ok()?;
        if idx < LOW_FD_LIMIT {
            self.low_entries.get_mut(idx).and_then(Option::as_mut)
        } else {
            self.high_entries.get_mut(&fd)
        }
    }

    #[inline]
    fn contains(&self, fd: RawFd) -> bool {
        let Ok(idx) = usize::try_from(fd) else {
            return false;
        };
        if idx < LOW_FD_LIMIT {
            self.low_entries.get(idx).is_some_and(Option::is_some)
        } else {
            self.high_entries.contains_key(&fd)
        }
    }

    fn insert(&mut self, fd: RawFd, entry: Entry) {
        let idx = fd as usize;
        if idx < LOW_FD_LIMIT {
            if self.low_entries.len() <= idx {
                self.low_entries.resize(idx + 1, None);
            }
            self.low_entries[idx] = Some(entry);
        } else {
            self.high_entries.insert(fd, entry);
        }
    }

    fn remove(&mut self, fd: RawFd) -> Option<Entry> {
        let idx = usize::try_from(fd).ok()?;
        if idx < LOW_FD_LIMIT {
            self.low_entries.get_mut(idx).and_then(Option::take)
        } else {
            self.high_entries.remove(&fd)
        }
    }

    /// Re-queues every currently desired registration after migrating the ring.
    fn mark_all_dirty_after_migrate(&mut self) {
        self.pending_cancels.clear();
        self.dirty_fds.clear();
        self.notifier_armed = false;
        for (idx, slot) in self.low_entries.iter_mut().enumerate() {
            if let Some(entry) = slot.as_mut() {
                entry.kernel_token = None;
                entry.in_dirty = entry.desired_armed;
                if entry.desired_armed {
                    self.dirty_fds.push(idx as RawFd);
                }
            }
        }
        for (&fd, entry) in self.high_entries.iter_mut() {
            entry.kernel_token = None;
            entry.in_dirty = entry.desired_armed;
            if entry.desired_armed {
                self.dirty_fds.push(fd);
            }
        }
    }
}

pub(crate) struct IoUringPoller {
    // Dropped before `ring_fd` so all mmap'd rings are unmapped before closing the fd.
    state: Mutex<RingState>,
    ring_fd: OwnedFd,
    notifier: OwnedFd,
    notified: AtomicBool,
    internal_wake: AtomicBool,
    notifier_signaled: AtomicBool,
    waiting: AtomicBool,
    /// `IORING_ENTER_NO_IOWAIT` where the kernel knows it, else 0.
    idle_wait_flag: u32,
}

impl IoUringPoller {
    pub(crate) fn new() -> io::Result<Self> {
        let (ring_fd, params, single_issuer, r_disabled, taskrun_flag) =
            setup_ring(true)?;
        // Require EXT_ARG (nanosecond timeout without extra SQEs) and NODROP
        // (guaranteed CQE delivery on modern kernels, 5.11+).
        let required = IORING_FEAT_EXT_ARG | IORING_FEAT_NODROP;
        if (params.features & required) != required {
            return Err(io::Error::from_raw_os_error(libc::ENOSYS));
        }

        let rings = MmapRings::map(ring_fd.as_raw_fd(), &params)?;
        // SAFETY: `eventfd` takes valid flags and returns a new fd or -1.
        let notifier = owned(unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) })?;

        let state = RingState {
            rings,
            cqe_skip: (params.features & IORING_FEAT_CQE_SKIP) != 0,
            taskrun_flag,
            single_issuer,
            ring_enabled: !r_disabled,
            owner_thread: None,
            notifier_armed: false,
            next_gen: 1,
            low_entries: Vec::with_capacity(64),
            high_entries: HashMap::new(),
            dirty_fds: Vec::with_capacity(16),
            pending_cancels: Vec::with_capacity(16),
        };

        Ok(Self {
            state: Mutex::new(state),
            ring_fd,
            notifier,
            notified: AtomicBool::new(false),
            internal_wake: AtomicBool::new(false),
            notifier_signaled: AtomicBool::new(false),
            waiting: AtomicBool::new(false),
            idle_wait_flag: if (params.features & IORING_FEAT_NO_IOWAIT) != 0 {
                IORING_ENTER_NO_IOWAIT
            } else {
                0
            },
        })
    }

    pub(crate) fn add_with_mode(
        &self,
        fd: RawFd,
        interest: Event,
        mode: PollMode,
    ) -> io::Result<()> {
        if fd < 0 {
            return Err(io::Error::from_raw_os_error(libc::EBADF));
        }
        let key = source_key(interest)?;
        let events = poll_events_mask(interest);
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.contains(fd) {
                return Err(io::Error::from_raw_os_error(libc::EEXIST));
            }
            state.insert(
                fd,
                Entry {
                    key,
                    events,
                    mode,
                    kernel_token: None,
                    desired_armed: true,
                    in_dirty: true,
                },
            );
            state.dirty_fds.push(fd);
        }
        if self.waiting.load(Ordering::Acquire) {
            self.wake_internal();
        }
        Ok(())
    }

    pub(crate) fn modify_with_mode(
        &self,
        fd: RawFd,
        interest: Event,
        mode: PollMode,
    ) -> io::Result<()> {
        let key = source_key(interest)?;
        let events = poll_events_mask(interest);
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = state.get_mut(fd) else {
                return Err(io::Error::from_raw_os_error(libc::ENOENT));
            };
            let old_token = entry.kernel_token.take();
            entry.key = key;
            entry.events = events;
            entry.mode = mode;
            entry.desired_armed = true;
            let push_dirty = !entry.in_dirty;
            entry.in_dirty = true;
            if let Some(tok) = old_token {
                state.pending_cancels.push(tok);
            }
            if push_dirty {
                state.dirty_fds.push(fd);
            }
        }
        if self.waiting.load(Ordering::Acquire) {
            self.wake_internal();
        }
        Ok(())
    }

    pub(crate) fn delete(&self, fd: RawFd) -> io::Result<()> {
        let mut wake_waiter = false;
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = state.remove(fd) else {
                return Err(io::Error::from_raw_os_error(libc::ENOENT));
            };
            if let Some(tok) = entry.kernel_token {
                state.pending_cancels.push(tok);
                // If an armed poll is being deleted before firing, submit the
                // cancellation now when safe on the ring's owning thread so the
                // kernel releases its `struct file*` reference before the caller
                // closes `fd` (required for immediate pipe/socket EPOLLHUP).
                let on_owner_thread = !state.single_issuer
                    || state.owner_thread == Some(std::thread::current().id());
                if state.ring_enabled && on_owner_thread && !self.waiting.load(Ordering::Acquire) {
                    let cancel_flags = if state.cqe_skip {
                        IOSQE_CQE_SKIP_SUCCESS
                    } else {
                        0
                    };
                    let ring_fd = self.ring_fd.as_raw_fd();
                    while let Some(target) = state.pending_cancels.pop() {
                        let sqe = make_poll_remove_sqe(target, cancel_flags);
                        push_or_flush(ring_fd, &mut state.rings, sqe)?;
                    }
                    let to_submit = state.rings.commit_sq();
                    if to_submit > 0 {
                        // GETEVENTS with min_complete=0 runs DEFER_TASKRUN work
                        // synchronously so `fput()` completes before returning.
                        io_uring_enter(ring_fd, to_submit, 0, IORING_ENTER_GETEVENTS, None)?;
                    }
                } else {
                    wake_waiter = true;
                }
            }
        }
        if wake_waiter && self.waiting.load(Ordering::Acquire) {
            self.wake_internal();
        }
        Ok(())
    }

    pub(crate) fn notify(&self) -> io::Result<()> {
        self.notified.store(true, Ordering::SeqCst);
        self.signal_notifier();
        Ok(())
    }

    fn wake_internal(&self) {
        self.internal_wake.store(true, Ordering::SeqCst);
        self.signal_notifier();
    }

    fn signal_notifier(&self) {
        if self
            .notifier_signaled
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            let count = 1u64;
            // SAFETY: `self.notifier` is a valid non-blocking eventfd and `count` is an 8-byte u64.
            unsafe { libc::write(self.notifier.as_raw_fd(), (&raw const count).cast(), 8) };
        }
    }

    pub(crate) fn wait(&self, events: &mut Events, timeout: Option<Duration>) -> io::Result<usize> {
        if self.waiting.swap(true, Ordering::Acquire) {
            events.clear();
            return Ok(0);
        }
        let result = self.wait_exclusive(events, timeout);
        self.waiting.store(false, Ordering::Release);
        result
    }

    fn wait_exclusive(&self, events: &mut Events, timeout: Option<Duration>) -> io::Result<usize> {
        events.clear();
        let ring_fd = self.ring_fd.as_raw_fd();
        let notifier_fd = self.notifier.as_raw_fd();
        let current_thread = std::thread::current().id();

        let mut start: Option<Instant> = None;
        let mut remaining = timeout;

        loop {
            let (to_submit, already_ready, skip_enter) = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                self.prepare_ring_for_wait(ring_fd, current_thread, &mut state)?;
                let to_submit = flush_pending_sqes(ring_fd, notifier_fd, &mut state)?;
                let already_ready = state.rings.cq_ready() > 0;
                let zero_timeout = remaining == Some(Duration::ZERO);
                let skip_enter = to_submit == 0
                    && (already_ready
                        || (zero_timeout
                            && state.taskrun_flag
                            && !state.rings.needs_kernel_enter()));
                (to_submit, already_ready, skip_enter)
            };

            let mut timed_out = remaining == Some(Duration::ZERO);

            if !skip_enter {
                let enter_res = if already_ready || timed_out {
                    // Non-blocking submit + taskrun drain.
                    io_uring_enter(ring_fd, to_submit, 0, IORING_ENTER_GETEVENTS, None)
                } else {
                    io_uring_enter(
                        ring_fd,
                        to_submit,
                        1,
                        IORING_ENTER_GETEVENTS | self.idle_wait_flag,
                        remaining,
                    )
                };

                match enter_res {
                    Ok(()) => {}
                    Err(err) if err.raw_os_error() == Some(libc::ETIME) => {
                        timed_out = true;
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {
                        if let Some(total) = timeout.filter(|t| !t.is_zero()) {
                            let s = *start.get_or_insert_with(Instant::now);
                            remaining = Some(total.saturating_sub(s.elapsed()));
                            if remaining == Some(Duration::ZERO) {
                                timed_out = true;
                            }
                        }
                        if !timed_out {
                            continue;
                        }
                    }
                    Err(err) => return Err(err),
                }
            }

            let saw_notify = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                drain_cqes(&mut state, events)
            };

            let mut user_wake = false;
            if saw_notify {
                let mut count = 0u64;
                // SAFETY: `self.notifier` is a valid non-blocking eventfd and `count` is an 8-byte u64.
                unsafe { libc::read(notifier_fd, (&raw mut count).cast(), 8) };
                self.notifier_signaled.store(false, Ordering::SeqCst);
                user_wake = self.notified.swap(false, Ordering::SeqCst);
                let _ = self.internal_wake.swap(false, Ordering::SeqCst);
            } else if self.notified.load(Ordering::Acquire) {
                // Handle a `notify()` that arrived before the initial notifier CQE or concurrently.
                let mut count = 0u64;
                // SAFETY: `self.notifier` is a valid non-blocking eventfd and `count` is an 8-byte u64.
                let n = unsafe { libc::read(notifier_fd, (&raw mut count).cast(), 8) };
                if n == 8 {
                    self.notifier_signaled.store(false, Ordering::SeqCst);
                    user_wake = self.notified.swap(false, Ordering::SeqCst);
                    let _ = self.internal_wake.swap(false, Ordering::SeqCst);
                }
            }

            if !events.is_empty() || user_wake || timed_out {
                return Ok(events.len());
            }

            // Woke up solely for stale/cancelled CQEs or an internal cross-thread wake;
            // adjust remaining timeout and continue waiting.
            if let Some(total) = timeout.filter(|t| !t.is_zero()) {
                let s = *start.get_or_insert_with(Instant::now);
                let rem = total.saturating_sub(s.elapsed());
                if rem.is_zero() {
                    return Ok(0);
                }
                remaining = Some(rem);
            }
        }
    }

    fn prepare_ring_for_wait(
        &self,
        ring_fd: RawFd,
        current_thread: ThreadId,
        state: &mut RingState,
    ) -> io::Result<()> {
        if !state.ring_enabled {
            // SAFETY: `ring_fd` is a valid io_uring fd initialized with `IORING_SETUP_R_DISABLED`.
            let rc = unsafe {
                libc::syscall(
                    libc::SYS_io_uring_register,
                    ring_fd as libc::c_long,
                    IORING_REGISTER_ENABLE_RINGS as libc::c_long,
                    ptr::null::<libc::c_void>(),
                    0 as libc::c_uint,
                )
            };
            if rc < 0 {
                return Err(io::Error::last_os_error());
            }
            state.ring_enabled = true;
            state.owner_thread = Some(current_thread);
            return Ok(());
        }

        if state.single_issuer {
            match state.owner_thread {
                None => state.owner_thread = Some(current_thread),
                Some(owner) if owner == current_thread => {}
                Some(_) => {
                    // A different thread is now calling `wait()` (e.g., async-io's
                    // multi-threaded reactor). Migrate to a multi-issuer ring in-place
                    // via `dup3` so `self.ring_fd` keeps its exact descriptor number.
                    migrate_to_multi_issuer(ring_fd, state)?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn as_raw_fd(&self) -> RawFd {
        self.ring_fd.as_raw_fd()
    }

    pub(crate) fn as_fd(&self) -> BorrowedFd<'_> {
        self.ring_fd.as_fd()
    }
}

fn migrate_to_multi_issuer(ring_fd: RawFd, state: &mut RingState) -> io::Result<()> {
    let (new_fd, params, _, _, taskrun_flag) = setup_ring(false)?;
    // Unmap existing rings by mapping the new rings first only after dup3,
    // or drop old rings via a placeholder after dup3. Map new rings on `new_fd`
    // first so any failure leaves the existing ring intact.
    let new_rings = MmapRings::map(new_fd.as_raw_fd(), &params)?;

    // Drop old mmaps before replacing `ring_fd` so the kernel releases the old ctx cleanly.
    let old_rings = std::mem::replace(&mut state.rings, new_rings);
    drop(old_rings);

    // SAFETY: `new_fd` and `ring_fd` are both valid open file descriptors;
    // `dup3` atomically replaces `ring_fd` with the new io_uring file description.
    let rc = unsafe { libc::dup3(new_fd.as_raw_fd(), ring_fd, libc::O_CLOEXEC) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    drop(new_fd);

    state.cqe_skip = (params.features & IORING_FEAT_CQE_SKIP) != 0;
    state.taskrun_flag = taskrun_flag;
    state.single_issuer = false;
    state.ring_enabled = true;
    state.owner_thread = None;
    state.mark_all_dirty_after_migrate();
    Ok(())
}

/// Flushes queued cancels, notifier arming, and dirty poll registrations into
/// the SQ ring. If the batch exceeds the SQ ring capacity, intermediate chunks
/// are submitted non-blockingly so no SQE is ever dropped. Returns the number
/// of committed SQEs ready for the final `io_uring_enter`.
fn flush_pending_sqes(
    ring_fd: RawFd,
    notifier_fd: RawFd,
    state: &mut RingState,
) -> io::Result<u32> {
    let cancel_flags = if state.cqe_skip {
        IOSQE_CQE_SKIP_SUCCESS
    } else {
        0
    };

    // 1. Arm the eventfd notifier if needed.
    if !state.notifier_armed {
        let sqe = make_poll_add_sqe(
            notifier_fd,
            libc::EPOLLIN as u32,
            IORING_POLL_ADD_MULTI,
            NOTIFY_USER_DATA,
        );
        push_or_flush(ring_fd, &mut state.rings, sqe)?;
        state.notifier_armed = true;
    }

    // 2. Submit any pending POLL_REMOVE cancellations.
    while let Some(target_token) = state.pending_cancels.pop() {
        let sqe = make_poll_remove_sqe(target_token, cancel_flags);
        push_or_flush(ring_fd, &mut state.rings, sqe)?;
    }

    // 3. Submit POLL_ADD for all dirty registrations.
    while let Some(fd) = state.dirty_fds.pop() {
        let Some(entry_copy) = state.get_mut(fd).map(|entry| {
            entry.in_dirty = false;
            *entry
        }) else {
            continue;
        };
        if !entry_copy.desired_armed || entry_copy.kernel_token.is_some() {
            continue;
        }
        let token = state.next_token(fd);
        let poll_len = match entry_copy.mode {
            PollMode::Edge => IORING_POLL_ADD_MULTI,
            PollMode::Oneshot | PollMode::Level | PollMode::EdgeOneshot => 0,
        };
        let sqe = make_poll_add_sqe(fd, entry_copy.events, poll_len, token);
        push_or_flush(ring_fd, &mut state.rings, sqe)?;
        if let Some(entry) = state.get_mut(fd) {
            entry.kernel_token = Some(token);
        }
    }

    Ok(state.rings.commit_sq())
}

fn push_or_flush(ring_fd: RawFd, rings: &mut MmapRings, sqe: IoUringSqe) -> io::Result<()> {
    if rings.push_sqe(sqe) {
        return Ok(());
    }
    let to_submit = rings.commit_sq();
    if to_submit > 0 {
        io_uring_enter(ring_fd, to_submit, 0, 0, None)?;
    }
    if !rings.push_sqe(sqe) {
        // Retry once more with GETEVENTS in case kernel needs to reap completions.
        io_uring_enter(ring_fd, 0, 0, IORING_ENTER_GETEVENTS, None)?;
        if !rings.push_sqe(sqe) {
            return Err(io::Error::from_raw_os_error(libc::EBUSY));
        }
    }
    Ok(())
}

fn drain_cqes(state: &mut RingState, events: &mut Events) -> bool {
    let mut saw_notify = false;
    let cap = events.list.capacity();

    // SAFETY: `cq_head` and `cq_tail` point into the live mapped CQ ring.
    let mut head = unsafe { (*state.rings.cq_head).load(Ordering::Relaxed) };
    // SAFETY: Acquire pairs with kernel's Release store to `cq_tail`.
    let tail = unsafe { (*state.rings.cq_tail).load(Ordering::Acquire) };
    let cq_mask = state.rings.cq_mask;
    let cqes_ptr = state.rings.cqes;

    while head != tail {
        let idx = (head & cq_mask) as usize;
        // SAFETY: `idx < cq_entries` because `cq_mask == cq_entries - 1`.
        let cqe = unsafe { *cqes_ptr.add(idx) };

        if cqe.user_data == NOTIFY_USER_DATA {
            head = head.wrapping_add(1);
            saw_notify = true;
            if (cqe.flags & IORING_CQE_F_MORE) == 0 {
                state.notifier_armed = false;
            }
            continue;
        }
        if cqe.user_data == CANCEL_USER_DATA {
            head = head.wrapping_add(1);
            continue;
        }

        let fd = cqe.user_data as u32 as RawFd;
        let Some(entry) = state.get_mut(fd) else {
            // Entry was deleted; ignore stale CQE.
            head = head.wrapping_add(1);
            continue;
        };
        if entry.kernel_token != Some(cqe.user_data) {
            // Entry was modified or fd was reused; ignore stale CQE.
            head = head.wrapping_add(1);
            continue;
        }

        let will_emit = cqe.res > 0;
        if will_emit && events.list.len() >= cap {
            // Output buffer full: leave this CQE in the ring for the next wait().
            break;
        }

        head = head.wrapping_add(1);

        let key = entry.key;
        let mode = entry.mode;
        let still_armed = (cqe.flags & IORING_CQE_F_MORE) != 0;
        let mut push_dirty = false;

        if !still_armed {
            entry.kernel_token = None;
            // Our own cancellations never get here: they take the token first.
            // The kernel cancels the polls a thread submitted when it ends,
            // though the sources may be others'; the next wait arms them again.
            let submitter_ended = cqe.res == -libc::ECANCELED;
            match mode {
                _ if submitter_ended && entry.desired_armed => {
                    if !entry.in_dirty {
                        entry.in_dirty = true;
                        push_dirty = true;
                    }
                }
                PollMode::Level | PollMode::Edge if entry.desired_armed && cqe.res >= 0 => {
                    if !entry.in_dirty {
                        entry.in_dirty = true;
                        push_dirty = true;
                    }
                }
                _ => {
                    entry.desired_armed = false;
                }
            }
        }
        if push_dirty {
            state.dirty_fds.push(fd);
        }

        if cqe.res > 0 {
            let revents = cqe.res as u32;
            if mode == PollMode::Edge {
                // Multishot polls can post multiple CQEs for the same fd in one
                // batch; coalesce them so `wait()` matches epoll's 1-per-fd rule.
                if let Some(existing) = events
                    .list
                    .iter_mut()
                    .find(|ev| { ev.u64 } == key as u64)
                {
                    existing.events |= revents;
                } else {
                    events.list.push(libc::epoll_event {
                        events: revents,
                        u64: key as u64,
                    });
                }
            } else {
                events.list.push(libc::epoll_event {
                    events: revents,
                    u64: key as u64,
                });
            }
        }
    }

    // SAFETY: `cq_head` points into the live mapped CQ ring; Release pairs with
    // kernel's Acquire load of `cq_head`.
    unsafe { (*state.rings.cq_head).store(head, Ordering::Release) };
    saw_notify
}

#[inline]
fn make_poll_add_sqe(fd: RawFd, events: u32, len: u32, user_data: u64) -> IoUringSqe {
    #[cfg(target_endian = "big")]
    let op_flags = events.rotate_left(16);
    #[cfg(target_endian = "little")]
    let op_flags = events;

    IoUringSqe {
        opcode: IORING_OP_POLL_ADD,
        flags: 0,
        ioprio: 0,
        fd,
        off: 0,
        addr: 0,
        len,
        op_flags,
        user_data,
        buf_index: 0,
        personality: 0,
        splice_fd_in: 0,
        addr3: 0,
        pad2: 0,
    }
}

#[inline]
fn make_poll_remove_sqe(target_user_data: u64, flags: u8) -> IoUringSqe {
    IoUringSqe {
        opcode: IORING_OP_POLL_REMOVE,
        flags,
        ioprio: 0,
        fd: -1,
        off: 0,
        addr: target_user_data,
        len: 0,
        op_flags: 0,
        user_data: CANCEL_USER_DATA,
        buf_index: 0,
        personality: 0,
        splice_fd_in: 0,
        addr3: 0,
        pad2: 0,
    }
}

#[inline]
fn poll_events_mask(interest: Event) -> u32 {
    let mut flags = 0u32;
    if interest.readable {
        flags |= READ_FLAGS;
    }
    if interest.writable {
        flags |= WRITE_FLAGS;
    }
    flags
}

fn setup_ring(prefer_single_issuer: bool) -> io::Result<(OwnedFd, IoUringParams, bool, bool, bool)> {
    let attempts: &[(u32, bool, bool, bool)] = if prefer_single_issuer {
        &[
            (
                IORING_SETUP_SINGLE_ISSUER
                    | IORING_SETUP_DEFER_TASKRUN
                    | IORING_SETUP_COOP_TASKRUN
                    | IORING_SETUP_TASKRUN_FLAG
                    | IORING_SETUP_SUBMIT_ALL
                    | IORING_SETUP_R_DISABLED
                    | IORING_SETUP_CQSIZE,
                true,
                true,
                true,
            ),
            (
                IORING_SETUP_SINGLE_ISSUER
                    | IORING_SETUP_DEFER_TASKRUN
                    | IORING_SETUP_TASKRUN_FLAG
                    | IORING_SETUP_SUBMIT_ALL
                    | IORING_SETUP_R_DISABLED
                    | IORING_SETUP_CQSIZE,
                true,
                true,
                true,
            ),
            (
                IORING_SETUP_COOP_TASKRUN
                    | IORING_SETUP_TASKRUN_FLAG
                    | IORING_SETUP_SUBMIT_ALL
                    | IORING_SETUP_CQSIZE,
                false,
                false,
                true,
            ),
            (IORING_SETUP_CQSIZE, false, false, false),
        ]
    } else {
        &[
            (
                IORING_SETUP_COOP_TASKRUN
                    | IORING_SETUP_TASKRUN_FLAG
                    | IORING_SETUP_SUBMIT_ALL
                    | IORING_SETUP_CQSIZE,
                false,
                false,
                true,
            ),
            (IORING_SETUP_CQSIZE, false, false, false),
        ]
    };

    let mut last_err = io::Error::from_raw_os_error(libc::EINVAL);
    for &(flags, single_issuer, r_disabled, taskrun_flag) in attempts {
        let mut params = IoUringParams {
            cq_entries: CQ_ENTRIES,
            flags,
            ..Default::default()
        };
        // SAFETY: `params` is a valid mutable `IoUringParams` struct passed to `io_uring_setup`.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_io_uring_setup,
                SQ_ENTRIES as libc::c_uint,
                &mut params as *mut IoUringParams,
            )
        };
        if fd >= 0 {
            return Ok((
                owned(fd as libc::c_int)?,
                params,
                single_issuer,
                r_disabled,
                taskrun_flag,
            ));
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EINVAL) {
            return Err(err);
        }
        last_err = err;
    }
    Err(last_err)
}

fn mmap_ring(ring_fd: RawFd, len: usize, offset: libc::off_t) -> io::Result<*mut libc::c_void> {
    // SAFETY: `ring_fd` is a valid io_uring fd and `offset` is one of the UAPI ring offsets.
    let ptr = unsafe {
        libc::mmap(
            ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_POPULATE,
            ring_fd,
            offset,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    Ok(ptr)
}

fn io_uring_enter(
    ring_fd: RawFd,
    to_submit: u32,
    min_complete: u32,
    flags: u32,
    timeout: Option<Duration>,
) -> io::Result<()> {
    let rc = if let Some(dur) = timeout.filter(|t| !t.is_zero() && *t < ENDLESS_TIMEOUT) {
        let ts = KernelTimespec {
            tv_sec: dur.as_secs() as i64,
            tv_nsec: dur.subsec_nanos() as i64,
        };
        let arg = IoUringGeteventsArg {
            sigmask: 0,
            sigmask_sz: 0,
            min_wait_usec: 0,
            ts: (&raw const ts) as usize as u64,
        };
        // SAFETY: `arg` and `ts` stay alive on the stack for the duration of the syscall.
        unsafe {
            libc::syscall(
                libc::SYS_io_uring_enter,
                ring_fd as libc::c_uint,
                to_submit as libc::c_uint,
                min_complete as libc::c_uint,
                (flags | IORING_ENTER_EXT_ARG) as libc::c_uint,
                &arg as *const IoUringGeteventsArg,
                std::mem::size_of::<IoUringGeteventsArg>() as libc::size_t,
            )
        }
    } else {
        // SAFETY: `sig` is null and `sigsz` is 0, valid for `io_uring_enter`.
        unsafe {
            libc::syscall(
                libc::SYS_io_uring_enter,
                ring_fd as libc::c_uint,
                to_submit as libc::c_uint,
                min_complete as libc::c_uint,
                flags as libc::c_uint,
                ptr::null::<libc::c_void>(),
                0 as libc::size_t,
            )
        }
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
