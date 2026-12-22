//! Side-by-side benchmark comparing the `epoll` and `io_uring` backends of
//! Denial's `polling` crate on a 120 Hz compositor loop simulation.
//!
//! Usage:
//!   bench_poller [--backend both|epoll|io_uring] [--frames 20000]

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks)]

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use polling::{Event, Events, PollMode, Poller, PollerBackend};

fn make_eventfd() -> OwnedFd {
    // SAFETY: `eventfd` takes valid flags and returns a new fd or -1.
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    assert!(fd >= 0, "eventfd failed");
    // SAFETY: `fd >= 0` is freshly owned.
    unsafe { OwnedFd::from_raw_fd(fd) }
}

fn make_pipe() -> (OwnedFd, OwnedFd) {
    let mut fds = [0; 2];
    // SAFETY: `fds` is a valid 2-element array for `pipe2`.
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
    assert_eq!(rc, 0, "pipe2 failed");
    // SAFETY: Both descriptors are freshly owned.
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}

#[inline]
fn signal_efd(fd: &OwnedFd) {
    let v = 1u64;
    // SAFETY: `fd` is a valid eventfd and `v` is an 8-byte u64.
    let n = unsafe { libc::write(fd.as_raw_fd(), (&raw const v).cast(), 8) };
    assert_eq!(n, 8);
}

#[inline]
fn write_byte(fd: &OwnedFd) {
    let b = [1u8];
    // SAFETY: `fd` is a valid pipe write end.
    let n = unsafe { libc::write(fd.as_raw_fd(), b.as_ptr().cast(), 1) };
    assert_eq!(n, 1);
}

#[inline]
fn drain_pipe(fd: &OwnedFd) {
    let mut buf = [0u8; 64];
    // SAFETY: `fd` is a valid pipe read end and `buf` is 64 writable bytes.
    let _ = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
}

#[derive(Clone, Copy)]
struct RusageSnap {
    user_us: u64,
    sys_us: u64,
    nvcsw: i64,
    nivcsw: i64,
}

fn get_rusage() -> RusageSnap {
    // SAFETY: `libc::rusage` is a plain C struct where zero-initialization is valid.
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `RUSAGE_SELF` and `&mut ru` are valid arguments for `getrusage`.
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    assert_eq!(rc, 0);
    RusageSnap {
        user_us: (ru.ru_utime.tv_sec as u64) * 1_000_000 + (ru.ru_utime.tv_usec as u64),
        sys_us: (ru.ru_stime.tv_sec as u64) * 1_000_000 + (ru.ru_stime.tv_usec as u64),
        nvcsw: ru.ru_nvcsw,
        nivcsw: ru.ru_nivcsw,
    }
}

struct BenchResult {
    backend: &'static str,
    elapsed: Duration,
    user_us: u64,
    sys_us: u64,
    nvcsw: i64,
    nivcsw: i64,
    events_seen: usize,
}

/// Scenario 1: 120 Hz compositor loop simulation.
/// Each frame registers 2 transient fence fds (PollMode::Level), wakes them +
/// a persistent Wayland-like pipe fd, waits, drains, deletes and closes both
/// transient fences, while a background thread periodically issues `notify()`.
fn bench_compositor_loop(backend: PollerBackend, frames: usize) -> BenchResult {
    let poller = Arc::new(Poller::new_with_backend(backend).expect("create poller"));
    let backend_name = poller.backend_name();
    let (wl_read, wl_write) = make_pipe();

    // SAFETY: `wl_read` stays open until deleted at the end of this function.
    unsafe {
        poller
            .add_with_mode(&wl_read, Event::readable(1), PollMode::Level)
            .expect("add persistent wayland fd");
    }

    // Background thread sending periodic cross-thread notify() pings (simulating
    // raster/Volition thread wakeups).
    let stop = Arc::new(AtomicBool::new(false));
    let notify_poller = Arc::clone(&poller);
    let notify_stop = Arc::clone(&stop);
    let notifier = thread::spawn(move || {
        let mut count = 0u64;
        while !notify_stop.load(Ordering::Relaxed) {
            let _ = notify_poller.notify();
            count += 1;
            if count.is_multiple_of(8) {
                thread::yield_now();
            }
        }
    });

    let mut events = Events::new();
    // Warm up the poller (enables io_uring on this thread).
    poller.wait(&mut events, Some(Duration::ZERO)).unwrap();

    let ru_start = get_rusage();
    let start = Instant::now();
    let mut events_seen = 0usize;

    for frame in 0..frames {
        let fence_a = make_eventfd();
        let fence_b = make_eventfd();
        let key_a = 100 + (frame & 0xff) * 2;
        let key_b = key_a + 1;

        // SAFETY: Both transient fences are deleted before being dropped below.
        unsafe {
            poller
                .add_with_mode(&fence_a, Event::readable(key_a), PollMode::Level)
                .unwrap();
            poller
                .add_with_mode(&fence_b, Event::readable(key_b), PollMode::Level)
                .unwrap();
        }

        write_byte(&wl_write);
        signal_efd(&fence_a);
        signal_efd(&fence_b);

        let mut got_wl = false;
        let mut got_a = false;
        let mut got_b = false;
        while !(got_wl && got_a && got_b) {
            let n = poller
                .wait(&mut events, Some(Duration::from_millis(10)))
                .unwrap();
            events_seen += n;
            for ev in events.iter() {
                if ev.key == 1 {
                    got_wl = true;
                } else if ev.key == key_a {
                    got_a = true;
                } else if ev.key == key_b {
                    got_b = true;
                }
            }
        }

        drain_pipe(&wl_read);
        poller.delete(&fence_a).unwrap();
        poller.delete(&fence_b).unwrap();
        drop(fence_a);
        drop(fence_b);
    }

    let elapsed = start.elapsed();
    let ru_end = get_rusage();

    stop.store(true, Ordering::Relaxed);
    notifier.join().unwrap();
    poller.delete(&wl_read).unwrap();

    BenchResult {
        backend: backend_name,
        elapsed,
        user_us: ru_end.user_us.saturating_sub(ru_start.user_us),
        sys_us: ru_end.sys_us.saturating_sub(ru_start.sys_us),
        nvcsw: ru_end.nvcsw - ru_start.nvcsw,
        nivcsw: ru_end.nivcsw - ru_start.nivcsw,
        events_seen,
    }
}

/// Scenario 2: Batched add/modify/delete burst (no fd creation overhead in loop;
/// pure poller registration + wait + removal cost).
fn bench_pure_poller_churn(backend: PollerBackend, frames: usize) -> BenchResult {
    let poller = Poller::new_with_backend(backend).expect("create poller");
    let backend_name = poller.backend_name();

    let persistent = make_eventfd();
    let fences: Vec<OwnedFd> = (0..4).map(|_| make_eventfd()).collect();
    signal_efd(&persistent);
    for f in &fences {
        signal_efd(f);
    }

    // SAFETY: `persistent` is deleted before drop.
    unsafe {
        poller
            .add_with_mode(&persistent, Event::readable(1), PollMode::Level)
            .unwrap();
    }

    let mut events = Events::new();
    poller.wait(&mut events, Some(Duration::ZERO)).unwrap();

    let ru_start = get_rusage();
    let start = Instant::now();
    let mut events_seen = 0usize;

    for _ in 0..frames {
        for (i, f) in fences.iter().enumerate() {
            // SAFETY: Deleted before `fences` is dropped.
            unsafe {
                poller
                    .add_with_mode(f, Event::readable(10 + i), PollMode::Level)
                    .unwrap();
            }
        }
        let n = poller
            .wait(&mut events, Some(Duration::from_millis(10)))
            .unwrap();
        events_seen += n;
        for f in &fences {
            poller.delete(f).unwrap();
        }
    }

    let elapsed = start.elapsed();
    let ru_end = get_rusage();
    poller.delete(&persistent).unwrap();

    BenchResult {
        backend: backend_name,
        elapsed,
        user_us: ru_end.user_us.saturating_sub(ru_start.user_us),
        sys_us: ru_end.sys_us.saturating_sub(ru_start.sys_us),
        nvcsw: ru_end.nvcsw - ru_start.nvcsw,
        nivcsw: ru_end.nivcsw - ru_start.nivcsw,
        events_seen,
    }
}

fn print_result(label: &str, frames: usize, res: &BenchResult) {
    let ms = res.elapsed.as_secs_f64() * 1000.0;
    let us_per_frame = (res.elapsed.as_secs_f64() * 1_000_000.0) / frames as f64;
    println!(
        "[{label}] backend={:<8} frames={frames} total={ms:7.2} ms  {us_per_frame:6.2} us/frame  user={} us  sys={} us  vcsw={}  ivcsw={}  events={}",
        res.backend, res.user_us, res.sys_us, res.nvcsw, res.nivcsw, res.events_seen
    );
}

fn main() {
    let mut mode = String::from("both");
    let mut frames = 20_000usize;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--backend" => {
                if let Some(val) = args.next() {
                    mode = val;
                }
            }
            "--frames" => {
                if let Some(val) = args.next() {
                    frames = val.parse().expect("valid --frames integer");
                }
            }
            other => {
                eprintln!("Unknown argument: {other}");
                std::process::exit(2);
            }
        }
    }

    let backends: Vec<PollerBackend> = match mode.as_str() {
        "epoll" => vec![PollerBackend::Epoll],
        "io_uring" => vec![PollerBackend::IoUring],
        "both" => vec![PollerBackend::Epoll, PollerBackend::IoUring],
        other => {
            eprintln!("Invalid --backend value: {other} (expected both|epoll|io_uring)");
            std::process::exit(2);
        }
    };

    let mut comp_results = Vec::new();
    for &b in &backends {
        let res = bench_compositor_loop(b, frames);
        print_result("compositor_120hz", frames, &res);
        comp_results.push(res);
    }
    if comp_results.len() == 2 {
        let speedup = comp_results[0].elapsed.as_secs_f64() / comp_results[1].elapsed.as_secs_f64();
        let sys_ratio = if comp_results[1].sys_us > 0 {
            comp_results[0].sys_us as f64 / comp_results[1].sys_us as f64
        } else {
            0.0
        };
        println!(
            "  => compositor_120hz speedup (io_uring vs epoll): {speedup:.2}x wall, {sys_ratio:.2}x less kernel CPU"
        );
    }

    let mut churn_results = Vec::new();
    for &b in &backends {
        let res = bench_pure_poller_churn(b, frames);
        print_result("pure_poller_4fd ", frames, &res);
        churn_results.push(res);
    }
    if churn_results.len() == 2 {
        let speedup =
            churn_results[0].elapsed.as_secs_f64() / churn_results[1].elapsed.as_secs_f64();
        let sys_ratio = if churn_results[1].sys_us > 0 {
            churn_results[0].sys_us as f64 / churn_results[1].sys_us as f64
        } else {
            0.0
        };
        println!(
            "  => pure_poller_4fd  speedup (io_uring vs epoll): {speedup:.2}x wall, {sys_ratio:.2}x less kernel CPU"
        );
    }
}
