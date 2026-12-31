//! Linux-only `polling` for Denial: the part of the polling 3.11 API that
//! calloop 0.14 and async-io 2.6 use, backed by raw Linux `io_uring` with
//! automatic fallback to `epoll_pwait2` / `epoll_wait`.
//!
//! In the default `io_uring` backend, `add`/`modify`/`delete` operations are
//! batched in userspace and submitted directly through the mmap'd Submission
//! Queue (SQ) ring in the single `io_uring_enter` call performed by `wait()`,
//! eliminating `epoll_ctl` syscalls completely. The backend can be selected
//! explicitly via `DENIAL_POLLER_BACKEND=epoll|io_uring`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

mod io_uring;

use std::fmt;
use std::io;
use std::num::NonZeroUsize;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use io_uring::IoUringPoller;

/// Reserved for the notifier; sources may not use it.
const NOTIFY_KEY: usize = usize::MAX;

pub(crate) const READ_FLAGS: u32 =
    (libc::EPOLLIN | libc::EPOLLHUP | libc::EPOLLERR | libc::EPOLLPRI) as u32;
pub(crate) const WRITE_FLAGS: u32 = (libc::EPOLLOUT | libc::EPOLLHUP | libc::EPOLLERR) as u32;

/// Selects which kernel backend [`Poller::new_with_backend`] initializes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PollerBackend {
    /// Try `io_uring` first and fall back to `epoll` if unavailable.
    Auto,
    /// Require the `io_uring` backend (return an error if unavailable).
    IoUring,
    /// Use the `epoll_pwait2` / `epoll_wait` backend.
    Epoll,
}

/// Interest in, or readiness of, the source registered under `key`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Event {
    pub key: usize,
    pub readable: bool,
    pub writable: bool,
}

impl Event {
    pub const fn new(key: usize, readable: bool, writable: bool) -> Event {
        Event {
            key,
            readable,
            writable,
        }
    }

    pub const fn all(key: usize) -> Event {
        Event::new(key, true, true)
    }

    pub const fn readable(key: usize) -> Event {
        Event::new(key, true, false)
    }

    pub const fn writable(key: usize) -> Event {
        Event::new(key, false, true)
    }

    pub const fn none(key: usize) -> Event {
        Event::new(key, false, false)
    }
}

/// How a registered source reports readiness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PollMode {
    /// Reported once, then disabled until the source is modified.
    Oneshot,
    /// Reported on every wait while ready.
    Level,
    /// Reported when it becomes ready.
    Edge,
    /// Reported once when it becomes ready, then disabled.
    EdgeOneshot,
}

impl PollMode {
    fn flags(self) -> u32 {
        match self {
            PollMode::Oneshot => libc::EPOLLONESHOT as u32,
            PollMode::Level => 0,
            PollMode::Edge => libc::EPOLLET as u32,
            PollMode::EdgeOneshot => (libc::EPOLLET | libc::EPOLLONESHOT) as u32,
        }
    }
}

/// A file descriptor that can be added to a [`Poller`].
pub trait AsRawSource {
    fn raw(&self) -> RawFd;
}

impl AsRawSource for RawFd {
    fn raw(&self) -> RawFd {
        *self
    }
}

impl<T: AsRawFd> AsRawSource for &T {
    fn raw(&self) -> RawFd {
        self.as_raw_fd()
    }
}

/// A registered file descriptor.
pub trait AsSource: AsFd {}

impl<T: AsFd> AsSource for T {}

/// Ready events filled in by [`Poller::wait`].
pub struct Events {
    pub(crate) list: Vec<libc::epoll_event>,
}

impl Events {
    pub fn new() -> Events {
        Events::with_capacity(NonZeroUsize::new(1024).unwrap())
    }

    pub fn with_capacity(capacity: NonZeroUsize) -> Events {
        Events {
            list: Vec::with_capacity(capacity.get()),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = Event> + '_ {
        self.list.iter().filter_map(|event| {
            // Copies: the kernel struct is packed on x86-64.
            let (flags, key) = (event.events, event.u64 as usize);
            (key != NOTIFY_KEY).then_some(Event {
                key,
                readable: flags & READ_FLAGS != 0,
                writable: flags & WRITE_FLAGS != 0,
            })
        })
    }

    pub fn clear(&mut self) {
        self.list.clear();
    }

    pub fn len(&self) -> usize {
        self.iter().count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn capacity(&self) -> NonZeroUsize {
        NonZeroUsize::new(self.list.capacity()).unwrap()
    }
}

impl Default for Events {
    fn default() -> Events {
        Events::new()
    }
}

impl fmt::Debug for Events {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

enum BackendImpl {
    IoUring(Box<IoUringPoller>),
    Epoll(EpollPoller),
}

/// An I/O poller backed by `io_uring` or `epoll`, with a notifier that wakes its waiter.
pub struct Poller {
    backend: BackendImpl,
}

impl Poller {
    pub fn new() -> io::Result<Poller> {
        let choice = match std::env::var("DENIAL_POLLER_BACKEND") {
            Ok(val) if val.eq_ignore_ascii_case("epoll") => PollerBackend::Epoll,
            Ok(val) if val.eq_ignore_ascii_case("io_uring") => PollerBackend::Auto,
            _ => PollerBackend::Auto,
        };
        Poller::new_with_backend(choice)
    }

    pub fn new_with_backend(backend: PollerBackend) -> io::Result<Poller> {
        match backend {
            PollerBackend::Epoll => Ok(Poller {
                backend: BackendImpl::Epoll(EpollPoller::new()?),
            }),
            PollerBackend::IoUring => Ok(Poller {
                backend: BackendImpl::IoUring(Box::new(IoUringPoller::new()?)),
            }),
            PollerBackend::Auto => match IoUringPoller::new() {
                Ok(uring) => Ok(Poller {
                    backend: BackendImpl::IoUring(Box::new(uring)),
                }),
                Err(err)
                    if matches!(
                        err.raw_os_error(),
                        Some(libc::ENOSYS | libc::EPERM | libc::EACCES | libc::EINVAL)
                    ) =>
                {
                    Ok(Poller {
                        backend: BackendImpl::Epoll(EpollPoller::new()?),
                    })
                }
                Err(err) => Err(err),
            },
        }
    }

    /// Name of the active kernel backend (`"io_uring"` or `"epoll"`).
    pub fn backend_name(&self) -> &'static str {
        match &self.backend {
            BackendImpl::IoUring(_) => "io_uring",
            BackendImpl::Epoll(_) => "epoll",
        }
    }

    pub fn supports_level(&self) -> bool {
        true
    }

    pub fn supports_edge(&self) -> bool {
        true
    }

    /// Adds a source in one-shot mode.
    ///
    /// # Safety
    ///
    /// The source must be deleted before it is closed.
    pub unsafe fn add(&self, source: impl AsRawSource, interest: Event) -> io::Result<()> {
        // SAFETY: Caller guarantees `source` stays open until deleted.
        unsafe { self.add_with_mode(source, interest, PollMode::Oneshot) }
    }

    /// Adds a source with the given [`PollMode`].
    ///
    /// # Safety
    ///
    /// The source must be deleted before it is closed.
    pub unsafe fn add_with_mode(
        &self,
        source: impl AsRawSource,
        interest: Event,
        mode: PollMode,
    ) -> io::Result<()> {
        match &self.backend {
            BackendImpl::IoUring(uring) => uring.add_with_mode(source.raw(), interest, mode),
            BackendImpl::Epoll(epoll) => epoll.add_with_mode(source.raw(), interest, mode),
        }
    }

    pub fn modify(&self, source: impl AsSource, interest: Event) -> io::Result<()> {
        self.modify_with_mode(source, interest, PollMode::Oneshot)
    }

    pub fn modify_with_mode(
        &self,
        source: impl AsSource,
        interest: Event,
        mode: PollMode,
    ) -> io::Result<()> {
        match &self.backend {
            BackendImpl::IoUring(uring) => {
                uring.modify_with_mode(source.as_fd().as_raw_fd(), interest, mode)
            }
            BackendImpl::Epoll(epoll) => {
                epoll.modify_with_mode(source.as_fd().as_raw_fd(), interest, mode)
            }
        }
    }

    pub fn delete(&self, source: impl AsSource) -> io::Result<()> {
        match &self.backend {
            BackendImpl::IoUring(uring) => uring.delete(source.as_fd().as_raw_fd()),
            BackendImpl::Epoll(epoll) => epoll.delete(source.as_fd().as_raw_fd()),
        }
    }

    /// Replaces `events` with the ready sources, waiting up to `timeout`
    /// (forever when `None`) or until [`Poller::notify`]. Returns the number
    /// of events. As upstream, a concurrent second waiter returns at once
    /// with no events.
    pub fn wait(&self, events: &mut Events, timeout: Option<Duration>) -> io::Result<usize> {
        match &self.backend {
            BackendImpl::IoUring(uring) => uring.wait(events, timeout),
            BackendImpl::Epoll(epoll) => epoll.wait(events, timeout),
        }
    }

    /// Wakes the current or next [`Poller::wait`].
    pub fn notify(&self) -> io::Result<()> {
        match &self.backend {
            BackendImpl::IoUring(uring) => uring.notify(),
            BackendImpl::Epoll(epoll) => epoll.notify(),
        }
    }
}

impl AsRawFd for Poller {
    fn as_raw_fd(&self) -> RawFd {
        match &self.backend {
            BackendImpl::IoUring(uring) => uring.as_raw_fd(),
            BackendImpl::Epoll(epoll) => epoll.epoll.as_raw_fd(),
        }
    }
}

impl AsFd for Poller {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match &self.backend {
            BackendImpl::IoUring(uring) => uring.as_fd(),
            BackendImpl::Epoll(epoll) => epoll.epoll.as_fd(),
        }
    }
}

impl fmt::Debug for Poller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Poller")
            .field("backend", &self.backend_name())
            .field("fd", &self.as_raw_fd())
            .finish_non_exhaustive()
    }
}

struct EpollPoller {
    epoll: OwnedFd,
    notifier: OwnedFd,
    notified: AtomicBool,
    waiting: AtomicBool,
    pwait2: bool,
}

impl EpollPoller {
    fn new() -> io::Result<EpollPoller> {
        // SAFETY: `epoll_create1` with `EPOLL_CLOEXEC` creates a new epoll fd or returns -1.
        let epoll = owned(unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) })?;
        // SAFETY: `eventfd` with valid flags creates a new eventfd or returns -1.
        let notifier = owned(unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) })?;
        let mut poller = EpollPoller {
            epoll,
            notifier,
            notified: AtomicBool::new(false),
            waiting: AtomicBool::new(false),
            pwait2: true,
        };
        poller.ctl(
            libc::EPOLL_CTL_ADD,
            poller.notifier.as_raw_fd(),
            NOTIFY_KEY,
            libc::EPOLLIN as u32,
        )?;
        // The instance is empty, so the probe returns at once.
        let mut probe = Vec::with_capacity(1);
        if let Err(error) = poller.epoll_wait(&mut probe, Some(Duration::ZERO)) {
            if error.raw_os_error() != Some(libc::ENOSYS) {
                return Err(error);
            }
            poller.pwait2 = false;
        }
        Ok(poller)
    }

    fn add_with_mode(&self, fd: RawFd, interest: Event, mode: PollMode) -> io::Result<()> {
        self.ctl(
            libc::EPOLL_CTL_ADD,
            fd,
            source_key(interest)?,
            interest_flags(interest, mode),
        )
    }

    fn modify_with_mode(&self, fd: RawFd, interest: Event, mode: PollMode) -> io::Result<()> {
        self.ctl(
            libc::EPOLL_CTL_MOD,
            fd,
            source_key(interest)?,
            interest_flags(interest, mode),
        )
    }

    fn delete(&self, fd: RawFd) -> io::Result<()> {
        self.ctl(libc::EPOLL_CTL_DEL, fd, 0, 0)
    }

    fn wait(&self, events: &mut Events, timeout: Option<Duration>) -> io::Result<usize> {
        if self.waiting.swap(true, Ordering::Acquire) {
            events.clear();
            return Ok(0);
        }
        let result = self.wait_exclusive(events, timeout);
        self.waiting.store(false, Ordering::Release);
        result
    }

    fn notify(&self) -> io::Result<()> {
        if self
            .notified
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            let count = 1u64;
            // Fails only when the counter is saturated, which wakes the waiter too.
            // SAFETY: `self.notifier` is a valid non-blocking eventfd and `count` is an 8-byte u64.
            unsafe { libc::write(self.notifier.as_raw_fd(), (&raw const count).cast(), 8) };
        }
        Ok(())
    }

    fn wait_exclusive(&self, events: &mut Events, timeout: Option<Duration>) -> io::Result<usize> {
        // Lazily sample `Instant::now()` only if `EINTR` actually interrupts the wait.
        let mut start: Option<Instant> = None;
        let mut remaining = timeout;
        loop {
            match self.epoll_wait(&mut events.list, remaining) {
                Ok(()) => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    if let Some(total) = timeout.filter(|t| !t.is_zero()) {
                        let s = *start.get_or_insert_with(Instant::now);
                        remaining = Some(total.saturating_sub(s.elapsed()));
                    }
                }
                Err(error) => return Err(error),
            }
        }
        if events
            .list
            .iter()
            .any(|event| { event.u64 } == NOTIFY_KEY as u64)
        {
            let mut count = 0u64;
            // A notify racing this read is covered by this wait returning.
            // SAFETY: `self.notifier` is a valid non-blocking eventfd and `count` is an 8-byte u64.
            unsafe { libc::read(self.notifier.as_raw_fd(), (&raw mut count).cast(), 8) };
            self.notified.store(false, Ordering::SeqCst);
        }
        Ok(events.len())
    }

    fn epoll_wait(
        &self,
        list: &mut Vec<libc::epoll_event>,
        timeout: Option<Duration>,
    ) -> io::Result<()> {
        list.clear();
        let capacity = list.capacity().min(libc::c_int::MAX as usize) as libc::c_long;
        let ready = if self.pwait2 {
            let timespec = timeout.map(|t| {
                // SAFETY: `libc::timespec` is a plain C struct where all-zero bytes are valid.
                let mut timespec: libc::timespec = unsafe { std::mem::zeroed() };
                timespec.tv_sec = t.as_secs().min(libc::time_t::MAX as u64) as libc::time_t;
                timespec.tv_nsec = t.subsec_nanos() as _;
                timespec
            });
            // SAFETY: `list` has room for `capacity` elements, `self.epoll` is valid, and
            // `timespec` lives across the syscall.
            unsafe {
                libc::syscall(
                    libc::SYS_epoll_pwait2,
                    self.epoll.as_raw_fd() as libc::c_long,
                    list.as_mut_ptr(),
                    capacity,
                    timespec
                        .as_ref()
                        .map_or(std::ptr::null(), |t| t as *const libc::timespec),
                    std::ptr::null::<libc::sigset_t>(),
                    0 as libc::size_t,
                )
            }
        } else {
            let millis = timeout.map_or(-1, |t| {
                t.as_nanos()
                    .div_ceil(1_000_000)
                    .min(libc::c_int::MAX as u128) as libc::c_int
            });
            // SAFETY: `list` has room for `capacity` elements and `self.epoll` is valid.
            unsafe {
                libc::epoll_wait(
                    self.epoll.as_raw_fd(),
                    list.as_mut_ptr(),
                    capacity as libc::c_int,
                    millis,
                )
            }
            .into()
        };
        if ready < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: Kernel initialized exactly `ready` elements (`0 <= ready <= capacity`).
        unsafe { list.set_len(ready as usize) };
        Ok(())
    }

    fn ctl(&self, op: libc::c_int, fd: RawFd, key: usize, flags: u32) -> io::Result<()> {
        let mut event = libc::epoll_event {
            events: flags,
            u64: key as u64,
        };
        // SAFETY: `self.epoll` is a valid epoll fd and `&mut event` is a valid epoll_event.
        if unsafe { libc::epoll_ctl(self.epoll.as_raw_fd(), op, fd, &mut event) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

pub(crate) fn owned(fd: libc::c_int) -> io::Result<OwnedFd> {
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd >= 0` is a freshly created file descriptor owned by the caller.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

pub(crate) fn source_key(interest: Event) -> io::Result<usize> {
    if interest.key == NOTIFY_KEY {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the key is not allowed to be `usize::MAX`",
        ));
    }
    Ok(interest.key)
}

fn interest_flags(interest: Event, mode: PollMode) -> u32 {
    let mut flags = mode.flags();
    if interest.readable {
        flags |= READ_FLAGS;
    }
    if interest.writable {
        flags |= WRITE_FLAGS;
    }
    flags
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::Arc;

    /// The backends this kernel runs. Without `io_uring` a test covers epoll
    /// alone and says so, past the harness that hides a passing test's output.
    fn backends() -> &'static [PollerBackend] {
        const ALL: [PollerBackend; 2] = [PollerBackend::Epoll, PollerBackend::IoUring];
        let Some(refusal) = io_uring_refusal() else {
            return &ALL;
        };
        let thread = std::thread::current();
        let test = thread.name().unwrap_or("test");
        let notice = format!("{test}: io_uring skipped: {refusal}\n");
        io::stderr().write_all(notice.as_bytes()).unwrap();
        &ALL[..1]
    }

    /// Why this kernel runs no `io_uring` at all: built without it, turned off
    /// or, as in Lix's build sandbox, refused. The kernel is not asked for one
    /// of our rings: turning that down stays a failure.
    fn io_uring_refusal() -> Option<io::Error> {
        // SAFETY: Without parameters the call creates nothing and always fails.
        let rc = unsafe { libc::syscall(libc::SYS_io_uring_setup, 0, std::ptr::null_mut::<u8>()) };
        assert_eq!(rc, -1);
        let error = io::Error::last_os_error();
        matches!(
            error.raw_os_error(),
            Some(libc::ENOSYS | libc::EPERM | libc::EACCES)
        )
        .then_some(error)
    }

    fn pipe() -> (OwnedFd, OwnedFd) {
        let mut fds = [0; 2];
        // SAFETY: `fds` is a valid 2-element array for `pipe2`.
        let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
        assert_eq!(rc, 0);
        // SAFETY: Both descriptors were freshly created by `pipe2`.
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    fn eventfd() -> OwnedFd {
        // SAFETY: `eventfd` returns a new fd or -1.
        owned(unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) }).unwrap()
    }

    fn signal_eventfd(fd: &OwnedFd) {
        let val = 1u64;
        // SAFETY: `fd` is a valid eventfd and `val` is an 8-byte u64.
        let n = unsafe { libc::write(fd.as_raw_fd(), (&raw const val).cast(), 8) };
        assert_eq!(n, 8);
    }

    fn put(fd: &OwnedFd) {
        // SAFETY: `fd` is a valid pipe write end.
        let n = unsafe { libc::write(fd.as_raw_fd(), [1u8].as_ptr().cast(), 1) };
        assert_eq!(n, 1);
    }

    fn take(fd: &OwnedFd) {
        let mut byte = [0u8; 64];
        // SAFETY: `fd` is a valid pipe read end and `byte` is 64 writable bytes.
        let n = unsafe { libc::read(fd.as_raw_fd(), byte.as_mut_ptr().cast(), 64) };
        assert!(n > 0);
    }

    fn ready(poller: &Poller) -> Vec<Event> {
        let mut events = Events::new();
        poller.wait(&mut events, Some(Duration::ZERO)).unwrap();
        events.iter().collect()
    }

    #[test]
    fn default_poller_uses_io_uring_on_supported_kernel() {
        let poller = Poller::new_with_backend(PollerBackend::Auto).unwrap();
        let expected = match io_uring_refusal() {
            None => "io_uring",
            Some(_) => "epoll",
        };
        assert_eq!(poller.backend_name(), expected);
    }

    #[test]
    fn notify_wakes_one_wait_and_rearms() {
        for &backend in backends() {
            let poller = Poller::new_with_backend(backend).unwrap();
            let mut events = Events::new();
            for _ in 0..3 {
                poller.notify().unwrap();
                poller.notify().unwrap();
                assert_eq!(poller.wait(&mut events, None).unwrap(), 0);
                assert!(events.is_empty());
                // Drained: the next wait times out.
                let start = Instant::now();
                assert_eq!(
                    poller
                        .wait(&mut events, Some(Duration::from_millis(5)))
                        .unwrap(),
                    0
                );
                assert!(start.elapsed() >= Duration::from_millis(5));
            }
        }
    }

    #[test]
    fn notify_from_another_thread_wakes_a_blocking_wait() {
        for &backend in backends() {
            let poller = Arc::new(Poller::new_with_backend(backend).unwrap());
            let notifier = Arc::clone(&poller);
            let thread = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                notifier.notify().unwrap();
            });
            let mut events = Events::new();
            assert_eq!(
                poller
                    .wait(&mut events, Some(Duration::from_secs(10)))
                    .unwrap(),
                0
            );
            thread.join().unwrap();
        }
    }

    #[test]
    fn timeout_is_never_early() {
        for &backend in backends() {
            let poller = Poller::new_with_backend(backend).unwrap();
            let mut events = Events::new();
            for micros in [100, 1500, 2300] {
                let timeout = Duration::from_micros(micros);
                let start = Instant::now();
                poller.wait(&mut events, Some(timeout)).unwrap();
                assert!(
                    start.elapsed() >= timeout,
                    "backend={backend:?} micros={micros}"
                );
            }
        }
    }

    #[test]
    fn the_longest_timeout_does_not_end_at_once() {
        for &backend in backends() {
            let poller = Arc::new(Poller::new_with_backend(backend).unwrap());
            let waker = Arc::clone(&poller);
            let start = Instant::now();
            let thread = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                waker.notify().unwrap();
            });
            let mut events = Events::new();
            poller.wait(&mut events, Some(Duration::MAX)).unwrap();
            assert!(start.elapsed() >= Duration::from_millis(50), "{backend:?}");
            thread.join().unwrap();
        }
    }

    #[test]
    fn epoll_pwait_fallback_rounds_up() {
        let mut poller = EpollPoller::new().unwrap();
        assert!(poller.pwait2, "kernel without epoll_pwait2");
        poller.pwait2 = false;
        let mut events = Events::new();
        let start = Instant::now();
        poller
            .wait(&mut events, Some(Duration::from_micros(1200)))
            .unwrap();
        assert!(start.elapsed() >= Duration::from_millis(2));
        poller.notify().unwrap();
        assert_eq!(poller.wait(&mut events, None).unwrap(), 0);
    }

    #[test]
    fn modes_report_as_epoll_does() {
        for &backend in backends() {
            let poller = Poller::new_with_backend(backend).unwrap();
            let (level_read, level_write) = pipe();
            let (once_read, once_write) = pipe();
            let (edge_read, edge_write) = pipe();
            let (edge_once_read, edge_once_write) = pipe();
            // SAFETY: All pipes remain open until deleted below.
            unsafe {
                poller
                    .add_with_mode(&level_read, Event::readable(1), PollMode::Level)
                    .unwrap();
                poller
                    .add_with_mode(&once_read, Event::readable(2), PollMode::Oneshot)
                    .unwrap();
                poller
                    .add_with_mode(&edge_read, Event::readable(3), PollMode::Edge)
                    .unwrap();
                poller
                    .add_with_mode(&edge_once_read, Event::readable(4), PollMode::EdgeOneshot)
                    .unwrap();
            }
            assert!(ready(&poller).is_empty(), "backend={backend:?}");
            for fd in [&level_write, &once_write, &edge_write, &edge_once_write] {
                put(fd);
            }
            let mut keys: Vec<_> = ready(&poller)
                .iter()
                .map(|e| (e.key, e.readable, e.writable))
                .collect();
            keys.sort();
            assert_eq!(
                keys,
                [
                    (1, true, false),
                    (2, true, false),
                    (3, true, false),
                    (4, true, false),
                ],
                "backend={backend:?}"
            );
            // Unread data: level repeats, one-shot & edge-oneshot are disarmed, edge waits for new data.
            assert_eq!(ready(&poller), [Event::readable(1)], "backend={backend:?}");
            poller.modify(&once_read, Event::readable(2)).unwrap();
            poller
                .modify_with_mode(&edge_once_read, Event::readable(4), PollMode::EdgeOneshot)
                .unwrap();
            put(&edge_write);
            let mut keys: Vec<_> = ready(&poller).iter().map(|e| e.key).collect();
            keys.sort();
            assert_eq!(keys, [1, 2, 3, 4], "backend={backend:?}");
            take(&level_read);
            poller.delete(&once_read).unwrap();
            poller.delete(&edge_read).unwrap();
            poller.delete(&edge_once_read).unwrap();
            assert!(ready(&poller).is_empty(), "backend={backend:?}");
            poller.delete(&level_read).unwrap();
        }
    }

    #[test]
    fn writable_and_hangup() {
        for &backend in backends() {
            let poller = Poller::new_with_backend(backend).unwrap();
            let (read, write) = pipe();
            // SAFETY: `write` stays open until deleted below.
            unsafe {
                poller
                    .add_with_mode(&write, Event::all(7), PollMode::Level)
                    .unwrap();
            }
            assert_eq!(
                ready(&poller),
                [Event::new(7, false, true)],
                "backend={backend:?}"
            );
            poller
                .modify_with_mode(&write, Event::none(7), PollMode::Level)
                .unwrap();
            assert!(ready(&poller).is_empty(), "backend={backend:?}");
            poller.delete(&write).unwrap();
            // SAFETY: `read` stays open until end of test (deleted below).
            unsafe {
                poller
                    .add_with_mode(&read, Event::readable(8), PollMode::Level)
                    .unwrap();
            }
            drop(write);
            // As upstream, a hangup reads as both readable and writable.
            assert_eq!(ready(&poller), [Event::all(8)], "backend={backend:?}");
            poller.delete(&read).unwrap();
        }
    }

    #[test]
    fn notifier_key_is_reserved() {
        for &backend in backends() {
            let poller = Poller::new_with_backend(backend).unwrap();
            let (read, _write) = pipe();
            // SAFETY: `read` stays open across the call (which fails immediately).
            let error = unsafe { poller.add(&read, Event::readable(NOTIFY_KEY)) }.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn rapid_1000_fds_add_signal_delete_close_and_fd_reuse() {
        for &backend in backends() {
            let poller = Poller::new_with_backend(backend).unwrap();
            let mut events = Events::new();
            // Repeatedly create, add, signal, wait, delete, and close 1000 transient
            // eventfds, forcing heavy fd number recycling in the kernel.
            for i in 0..1000usize {
                let fd = eventfd();
                // SAFETY: `fd` is deleted before being dropped.
                unsafe {
                    poller
                        .add_with_mode(&fd, Event::readable(i), PollMode::Level)
                        .unwrap();
                }
                if i % 3 == 0 {
                    // Delete before wait (never even submitted in io_uring) and drop immediately.
                    poller.delete(&fd).unwrap();
                    drop(fd);
                    continue;
                }
                if i % 3 == 1 {
                    // Arm via wait(0), then delete while still armed in kernel, close, and recycle fd!
                    assert_eq!(poller.wait(&mut events, Some(Duration::ZERO)).unwrap(), 0);
                    signal_eventfd(&fd);
                    poller.delete(&fd).unwrap();
                    drop(fd);
                    // Immediately open a fresh eventfd (typically reuses the exact same fd number)
                    // and verify no stale event for key `i` is ever reported.
                    let fresh = eventfd();
                    // SAFETY: `fresh` is deleted before being dropped.
                    unsafe {
                        poller
                            .add_with_mode(&fresh, Event::readable(10_000 + i), PollMode::Level)
                            .unwrap();
                    }
                    assert_eq!(poller.wait(&mut events, Some(Duration::ZERO)).unwrap(), 0);
                    signal_eventfd(&fresh);
                    assert_eq!(poller.wait(&mut events, Some(Duration::ZERO)).unwrap(), 1);
                    assert_eq!(
                        events.iter().collect::<Vec<_>>(),
                        [Event::readable(10_000 + i)]
                    );
                    poller.delete(&fresh).unwrap();
                    drop(fresh);
                    continue;
                }
                signal_eventfd(&fd);
                assert_eq!(poller.wait(&mut events, Some(Duration::ZERO)).unwrap(), 1);
                assert_eq!(events.iter().collect::<Vec<_>>(), [Event::readable(i)]);
                poller.delete(&fd).unwrap();
                drop(fd);
            }
        }
    }

    #[test]
    fn batch_exceeding_sq_capacity_delivers_all_events() {
        for &backend in backends() {
            let poller = Poller::new_with_backend(backend).unwrap();
            let count = 400usize; // Exceeds SQ_ENTRIES (256) in a single wait().
            let fds: Vec<OwnedFd> = (0..count).map(|_| eventfd()).collect();
            for (i, fd) in fds.iter().enumerate() {
                signal_eventfd(fd);
                // SAFETY: `fds` stay open until deleted at the end of this test.
                unsafe {
                    poller
                        .add_with_mode(fd, Event::readable(i), PollMode::Oneshot)
                        .unwrap();
                }
            }
            let mut events = Events::with_capacity(NonZeroUsize::new(64).unwrap());
            let mut seen = vec![false; count];
            let mut total = 0usize;
            while total < count {
                let n = poller
                    .wait(&mut events, Some(Duration::from_millis(50)))
                    .unwrap();
                assert!(n > 0, "backend={backend:?} stalled at {total}/{count}");
                for ev in events.iter() {
                    assert!(!seen[ev.key], "duplicate key {}", ev.key);
                    seen[ev.key] = true;
                    total += 1;
                }
            }
            assert_eq!(total, count);
            for fd in &fds {
                poller.delete(fd).unwrap();
            }
        }
    }

    #[test]
    fn cross_thread_add_wakes_blocking_wait() {
        for &backend in backends() {
            let poller = Arc::new(Poller::new_with_backend(backend).unwrap());
            let (read, write) = pipe();
            put(&write);

            let p2 = Arc::clone(&poller);
            let read_raw = read.as_raw_fd();
            let adder = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(15));
                // SAFETY: `read` outlives the thread and is deleted below.
                unsafe {
                    p2.add_with_mode(read_raw, Event::readable(42), PollMode::Oneshot)
                        .unwrap();
                }
            });

            let mut events = Events::new();
            let n = poller
                .wait(&mut events, Some(Duration::from_secs(5)))
                .unwrap();
            assert_eq!(n, 1, "backend={backend:?}");
            assert_eq!(events.iter().collect::<Vec<_>>(), [Event::readable(42)]);
            adder.join().unwrap();
            poller.delete(&read).unwrap();
        }
    }

    #[test]
    fn multi_thread_waiter_migration_works() {
        // Simulates async-io's pattern where different threads sequentially call `wait()`.
        for &backend in backends() {
            let poller = Arc::new(Poller::new_with_backend(backend).unwrap());
            let fd = eventfd();
            // SAFETY: `fd` stays open until deleted at the end of this test.
            unsafe {
                poller
                    .add_with_mode(&fd, Event::readable(99), PollMode::Level)
                    .unwrap();
            }
            let mut events = Events::new();
            assert_eq!(poller.wait(&mut events, Some(Duration::ZERO)).unwrap(), 0);

            signal_eventfd(&fd);
            let p2 = Arc::clone(&poller);
            let handle = std::thread::spawn(move || {
                let mut ev = Events::new();
                let n = p2.wait(&mut ev, Some(Duration::from_secs(2))).unwrap();
                assert_eq!(n, 1);
                ev.iter().collect::<Vec<_>>()
            });
            let got = handle.join().unwrap();
            assert_eq!(got, [Event::readable(99)]);

            // Wait again on original thread after migration.
            assert_eq!(poller.wait(&mut events, Some(Duration::ZERO)).unwrap(), 1);
            assert_eq!(events.iter().collect::<Vec<_>>(), [Event::readable(99)]);
            poller.delete(&fd).unwrap();
        }
    }

    #[test]
    fn a_registration_outlives_the_thread_that_waited() {
        // async-io waits on whichever thread is idle. The kernel cancels the
        // polls a thread submitted when that thread ends, as each closed D-Bus
        // connection's does; the other sources must keep waking the poller.
        for &backend in backends() {
            for mode in [PollMode::Oneshot, PollMode::Level, PollMode::Edge] {
                let poller = Arc::new(Poller::new_with_backend(backend).unwrap());
                let fd = eventfd();
                let mut events = Events::new();
                // This thread owns the ring first, so the next one shares it.
                assert_eq!(poller.wait(&mut events, Some(Duration::ZERO)).unwrap(), 0);
                // SAFETY: `fd` stays open until deleted at the end of this test.
                unsafe {
                    poller
                        .add_with_mode(&fd, Event::readable(7), mode)
                        .unwrap();
                }
                let waiter = Arc::clone(&poller);
                std::thread::spawn(move || {
                    let mut events = Events::new();
                    assert_eq!(waiter.wait(&mut events, Some(Duration::ZERO)).unwrap(), 0);
                })
                .join()
                .unwrap();
                // The cancellation arrives a moment after the thread is gone.
                assert_eq!(
                    poller
                        .wait(&mut events, Some(Duration::from_millis(50)))
                        .unwrap(),
                    0
                );

                signal_eventfd(&fd);
                let n = poller
                    .wait(&mut events, Some(Duration::from_secs(2)))
                    .unwrap();
                assert_eq!(n, 1, "backend={backend:?} mode={mode:?}");
                assert_eq!(events.iter().collect::<Vec<_>>(), [Event::readable(7)]);
                poller.delete(&fd).unwrap();
            }
        }
    }
}
