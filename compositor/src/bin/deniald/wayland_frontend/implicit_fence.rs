//! The implicit acquire fence of a DMA-BUF commit.
//!
//! A client without wp_linux_drm_syncobj_v1 leaves its write fence in the
//! DMA-BUF's reservation object. The commit waits for a sync_file the kernel
//! exports from it (`DMA_BUF_IOCTL_EXPORT_SYNC_FILE`, Linux 6.0): a
//! descriptor of its own per commit, holding the writes made until then.
//! Polling the DMA-BUF instead puts the buffer's own descriptor in epoll,
//! which refuses it (`EEXIST`) when a client commits the same buffer again
//! before the first wait ends, and waits for writes made after the commit.

use denial_kms::client_release;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{
    EventSource, Interest, Mode, Poll, PostAction, Readiness, Token, TokenFactory,
};
use smithay::wayland::compositor::{Blocker, BlockerState};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// `_IOWR('b', 2, struct dma_buf_export_sync_file)`.
const DMA_BUF_IOCTL_EXPORT_SYNC_FILE: libc::c_ulong = 0xc008_6202;
/// The fences a reader waits for: the writes.
const DMA_BUF_SYNC_READ: u32 = 1;

#[repr(C)]
struct ExportSyncFile {
    flags: u32,
    fd: i32,
}

/// The writes `dmabuf` waits for now, as one sync_file; `None` when they are
/// done. An error means the kernel cannot export them.
pub(super) fn export(dmabuf: &Dmabuf) -> std::io::Result<Option<OwnedFd>> {
    let mut fence: Option<OwnedFd> = None;
    for plane in dmabuf.handles() {
        let mut request = ExportSyncFile {
            flags: DMA_BUF_SYNC_READ,
            fd: -1,
        };
        // SAFETY: the request is the kernel's struct dma_buf_export_sync_file,
        // which the ioctl reads and fills.
        let result = unsafe {
            libc::ioctl(
                plane.as_raw_fd(),
                DMA_BUF_IOCTL_EXPORT_SYNC_FILE,
                &mut request,
            )
        };
        if result < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: the kernel returned a new descriptor this function owns.
        let exported = unsafe { OwnedFd::from_raw_fd(request.fd) };
        fence = Some(match fence {
            Some(earlier) => client_release::merge(&earlier, &exported)?,
            None => exported,
        });
    }
    Ok(fence.filter(|fence| !signalled(fence)))
}

pub(super) fn signalled(fence: &OwnedFd) -> bool {
    let mut poll = libc::pollfd {
        fd: fence.as_fd().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd for a descriptor this module owns.
    unsafe { libc::poll(&mut poll, 1, 0) > 0 }
}

/// Holds a commit until its sync_file signals.
pub(super) fn wait(fence: OwnedFd) -> (FenceBlocker, FenceSource) {
    let signal = Arc::new(AtomicBool::new(false));
    (
        FenceBlocker(signal.clone()),
        FenceSource {
            fence: Generic::new(fence, Interest::READ, Mode::OneShot),
            signal,
        },
    )
}

#[derive(Debug)]
pub(super) struct FenceBlocker(Arc<AtomicBool>);

impl Blocker for FenceBlocker {
    fn state(&self) -> BlockerState {
        if self.0.load(Ordering::SeqCst) {
            BlockerState::Released
        } else {
            BlockerState::Pending
        }
    }
}

pub(super) struct FenceSource {
    fence: Generic<OwnedFd>,
    signal: Arc<AtomicBool>,
}

impl EventSource for FenceSource {
    type Event = ();
    type Metadata = ();
    type Ret = std::io::Result<()>;
    type Error = std::io::Error;

    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: F,
    ) -> Result<PostAction, Self::Error>
    where
        F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        let mut signalled = false;
        self.fence.process_events(readiness, token, |_, _| {
            signalled = true;
            Ok(PostAction::Remove)
        })?;
        if !signalled {
            return Ok(PostAction::Continue);
        }
        self.signal.store(true, Ordering::SeqCst);
        callback((), &mut ())?;
        Ok(PostAction::Remove)
    }

    fn register(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> smithay::reexports::calloop::Result<()> {
        self.fence.register(poll, token_factory)
    }

    fn reregister(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> smithay::reexports::calloop::Result<()> {
        self.fence.reregister(poll, token_factory)
    }

    fn unregister(&mut self, poll: &mut Poll) -> smithay::reexports::calloop::Result<()> {
        self.fence.unregister(poll)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::calloop::EventLoop;
    use std::time::Duration;

    fn event_fd() -> OwnedFd {
        // SAFETY: valid eventfd flags; the new descriptor is owned here.
        unsafe { OwnedFd::from_raw_fd(libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC)) }
    }

    fn signal(fd: &OwnedFd) {
        let one = 1u64;
        // SAFETY: writes eight bytes from a valid u64 to an eventfd.
        let written = unsafe { libc::write(fd.as_raw_fd(), (&raw const one).cast(), 8) };
        assert_eq!(written, 8);
    }

    #[test]
    fn two_waits_on_one_buffer_both_release() {
        // Two commits of one buffer each wait on a descriptor of their own:
        // both register, where the buffer's own descriptor would not.
        let mut event_loop: EventLoop<usize> = EventLoop::try_new().unwrap();
        let first = event_fd();
        let second = event_fd();
        let (first_fd, second_fd) = (first.try_clone().unwrap(), second.try_clone().unwrap());
        let (first_blocker, first_source) = wait(first);
        let (second_blocker, second_source) = wait(second);
        for source in [first_source, second_source] {
            event_loop
                .handle()
                .insert_source(source, |(), (), released| {
                    *released += 1;
                    Ok(())
                })
                .expect("each wait registers");
        }
        let mut released = 0;
        event_loop
            .dispatch(Some(Duration::ZERO), &mut released)
            .unwrap();
        assert_eq!(released, 0);
        assert_eq!(first_blocker.state(), BlockerState::Pending);

        signal(&first_fd);
        signal(&second_fd);
        event_loop
            .dispatch(Some(Duration::from_millis(50)), &mut released)
            .unwrap();
        assert_eq!(released, 2);
        assert_eq!(first_blocker.state(), BlockerState::Released);
        assert_eq!(second_blocker.state(), BlockerState::Released);
    }

    #[test]
    fn a_signalled_fence_is_seen() {
        let fence = event_fd();
        assert!(!signalled(&fence));
        signal(&fence);
        assert!(signalled(&fence));
    }
}
