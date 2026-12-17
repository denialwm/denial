//! Deadlines on GPU fences (`SYNC_IOC_SET_DEADLINE`, Linux 6.4).
//!
//! A deadline tells the fence's driver when its work is needed. msm raises
//! the GPU clock when a fence is still pending shortly before its deadline;
//! other drivers may ignore it. The hint never waits and never changes who
//! owns the fence.

use std::os::fd::BorrowedFd;
use std::time::Instant;

use smithay::reexports::rustix::{io, ioctl, time};

#[repr(C)]
struct SyncSetDeadline {
    deadline_ns: u64,
    pad: u64,
}

const _: () = assert!(std::mem::size_of::<SyncSetDeadline>() == 16);

/// CLOCK_MONOTONIC now, in nanoseconds.
pub(crate) fn monotonic_now_ns() -> u64 {
    let now = time::clock_gettime(time::ClockId::Monotonic);
    now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64
}

/// `deadline` on CLOCK_MONOTONIC; a past instant is now.
pub(crate) fn monotonic_ns(deadline: Instant) -> u64 {
    let now = Instant::now();
    monotonic_now_ns() + deadline.saturating_duration_since(now).as_nanos() as u64
}

/// Sets `deadline_ns` (CLOCK_MONOTONIC) on the sync_file `fence`.
pub(crate) fn set(fence: BorrowedFd<'_>, deadline_ns: u64) -> io::Result<()> {
    // Linux sync_file.h: _IOW('>', 5, struct sync_set_deadline).
    const REQUEST: ioctl::Opcode = ioctl::opcode::write::<SyncSetDeadline>(b'>', 5);
    // SAFETY: this exact C-layout UAPI struct has zero padding and the
    // borrowed descriptor remains valid for the synchronous ioctl call.
    unsafe {
        ioctl::ioctl(
            fence,
            ioctl::Setter::<REQUEST, _>::new(SyncSetDeadline {
                deadline_ns,
                pad: 0,
            }),
        )
    }
}
