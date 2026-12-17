//! Optional urgency hints for an already exported GPU completion fence.

use std::os::fd::BorrowedFd;
use std::sync::atomic::{AtomicBool, Ordering};

use smithay::reexports::rustix::io;

use crate::sync_file_deadline;

#[derive(Default)]
pub(crate) struct GpuDeadlineHints {
    unavailable: AtomicBool,
}

impl GpuDeadlineHints {
    /// Uses the frame's CLOCK_MONOTONIC target. Flutter omits targets which
    /// were already missed before rasterization; those frames need completion
    /// now. The hint neither waits on the fence nor changes governor settings.
    /// Unsupported kernels disable further attempts for this renderer only.
    pub(crate) fn set(&self, fence: BorrowedFd<'_>, target_ns: u64) -> io::Result<bool> {
        if self.unavailable.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let deadline_ns = if target_ns != 0 {
            target_ns
        } else {
            sync_file_deadline::monotonic_now_ns()
        };
        if let Err(error) = sync_file_deadline::set(fence, deadline_ns) {
            if error != io::Errno::INTR {
                self.unavailable.store(true, Ordering::Relaxed);
            }
            return Err(error);
        }
        Ok(true)
    }
}
