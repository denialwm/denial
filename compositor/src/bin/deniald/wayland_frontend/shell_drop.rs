//! Data dragged out of a Wayland client and dropped on the shell.
//!
//! The shell is no Wayland client, so a drag over it has no focus and Smithay
//! would cancel the source on release. While a shell surface accepts the drag,
//! that cancellation waits for the drop to be decided here.
use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::ffi::CStr;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use smithay::input::dnd::{DndAction, Source, SourceMetadata};
use smithay::reexports::calloop::{
    Interest, Mode, PostAction, RegistrationToken,
    generic::Generic,
    timer::{TimeoutAction, Timer},
};
use smithay::reexports::rustix::io::{Errno, read};
use smithay::utils::IsAlive;
use tracing::warn;

use crate::{RuntimeState, flutter_runtime::FlutterRuntime};

pub(crate) const REPLY_CHANNEL: &str = "denial/shell_drop";
const EVENT_CHANNEL: &CStr = c"denial/shell_drop_events";
const MAXIMUM_BYTES: usize = 32 * 1024 * 1024;
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(5);
const TRANSFER_CHUNK_BYTES: usize = 64 * 1024;

/// What the surface under the pointer takes from a drag.
#[derive(Debug, Deserialize)]
pub(crate) struct ShellDropReply {
    drag: u64,
    mime: Option<String>,
}

/// The first byte of a message to the shell; the drag's number follows.
#[derive(Clone, Copy)]
enum Event {
    /// A drag began. The payload is its MIME types, one per line.
    Started = 1,
    /// It ended somewhere else.
    Ended = 2,
    /// It was dropped on the shell.
    Dropped = 3,
    /// The dropped data. Empty when the application did not deliver it.
    Data = 4,
}

#[derive(Default)]
pub(super) struct ShellDrops {
    serial: u64,
    drag: Option<Drag>,
    transfers: HashMap<u64, Transfer>,
    events: VecDeque<Vec<u8>>,
}

struct Drag {
    id: u64,
    source: Arc<dyn Source>,
    accepted: Accepted,
}

struct Transfer {
    source: Arc<dyn Source>,
    reader: RegistrationToken,
}

/// The MIME type the shell accepted, while the shell is the drag's target.
type Accepted = Arc<Mutex<Option<String>>>;

pub(super) struct ShellDropSource {
    inner: Arc<dyn Source>,
    accepted: Accepted,
}

impl ShellDrops {
    /// Follows a drag, and returns the source its grab has to use.
    pub(super) fn start(&mut self, source: impl Source) -> ShellDropSource {
        let inner: Arc<dyn Source> = Arc::new(source);
        let accepted = Accepted::default();
        // A drag without metadata stays inside its own client.
        let offered = inner.metadata().filter(|metadata| {
            metadata.dnd_actions.is_empty() || metadata.dnd_actions.contains(&DndAction::Copy)
        });
        if let Some(metadata) = offered {
            self.serial += 1;
            self.drag = Some(Drag {
                id: self.serial,
                source: Arc::clone(&inner),
                accepted: Arc::clone(&accepted),
            });
            self.send(
                Event::Started,
                self.serial,
                metadata.mime_types.join("\n").as_bytes(),
            );
        }
        ShellDropSource { inner, accepted }
    }

    fn send(&mut self, event: Event, drag: u64, payload: &[u8]) {
        let mut message = Vec::with_capacity(9 + payload.len());
        message.push(event as u8);
        message.extend_from_slice(&drag.to_le_bytes());
        message.extend_from_slice(payload);
        self.events.push_back(message);
    }

    fn reply(&mut self, reply: ShellDropReply) {
        let Some(drag) = self.drag.as_ref().filter(|drag| drag.id == reply.drag) else {
            return;
        };
        let Some(metadata) = drag.source.metadata() else {
            return;
        };
        let mime = reply.mime.filter(|mime| metadata.mime_types.contains(mime));
        {
            let mut accepted = drag.accepted.lock().unwrap();
            if *accepted == mime {
                return;
            }
            accepted.clone_from(&mime);
        }
        if metadata.dnd_actions.contains(&DndAction::Copy) {
            drag.source.choose_action(if mime.is_some() {
                DndAction::Copy
            } else {
                DndAction::None
            });
        }
        drag.source.accepted(mime);
    }
}

impl super::WaylandFrontend {
    pub(crate) fn has_shell_drop_events(&self) -> bool {
        !self.shell_drops.events.is_empty()
    }
}

impl IsAlive for ShellDropSource {
    fn alive(&self) -> bool {
        self.inner.alive()
    }
}

impl Source for ShellDropSource {
    fn is_client_local(&self, target: &dyn std::any::Any) -> bool {
        self.inner.is_client_local(target)
    }

    fn metadata(&self) -> Option<SourceMetadata> {
        self.inner.metadata()
    }

    fn accepted(&self, mime_type: Option<String>) {
        // A client answered, so the drag left the shell.
        self.accepted.lock().unwrap().take();
        self.inner.accepted(mime_type);
    }

    fn choose_action(&self, action: DndAction) {
        self.inner.choose_action(action);
    }

    fn send(&self, mime_type: &str, fd: OwnedFd) {
        self.inner.send(mime_type, fd);
    }

    fn drop_performed(&self) {
        self.inner.drop_performed();
    }

    fn cancel(&self) {
        if self.accepted.lock().unwrap().is_none() {
            self.inner.cancel();
        }
    }

    fn finished(&self) {
        self.inner.finished();
    }
}

/// Ends the drag. `on_shell` is whether it was released where no client is.
pub(super) fn finish(state: &mut RuntimeState, on_shell: bool, validated: bool) {
    let locked = state.secure_session_locked();
    let drops = &mut state.frontend_mut().shell_drops;
    let Some(drag) = drops.drag.take() else {
        return;
    };
    let accepted = drag.accepted.lock().unwrap().take();
    if let Some(mime) = accepted {
        if on_shell && !locked {
            drops.send(Event::Dropped, drag.id, &[]);
            drag.source.drop_performed();
            if let Err(error) = receive(state, drag.id, Arc::clone(&drag.source), &mime) {
                warn!(%error, mime, "could not receive a drop on the shell");
                drag.source.cancel();
                let drops = &mut state.frontend_mut().shell_drops;
                drops.send(Event::Data, drag.id, &[]);
            }
            return;
        }
        if !validated {
            drag.source.cancel();
        }
    }
    drops.send(Event::Ended, drag.id, &[]);
}

fn receive(
    state: &mut RuntimeState,
    drag: u64,
    source: Arc<dyn Source>,
    mime: &str,
) -> Result<(), Box<dyn Error>> {
    let (reader, writer) = UnixStream::pair()?;
    reader.set_nonblocking(true)?;
    let handle = state.frontend().loop_handle.clone();
    let mut data = Vec::new();
    let reader = handle.insert_source(
        Generic::new(reader, Interest::READ, Mode::Level),
        move |_, reader, state| {
            let mut chunk = [0u8; TRANSFER_CHUNK_BYTES];
            loop {
                let received = match read(reader.as_fd(), &mut chunk) {
                    Ok(0) => Some(std::mem::take(&mut data)),
                    Ok(length) if data.len() + length <= MAXIMUM_BYTES => {
                        data.extend_from_slice(&chunk[..length]);
                        continue;
                    }
                    Err(Errno::INTR) => continue,
                    Err(Errno::AGAIN) => return Ok(PostAction::Continue),
                    Ok(_) | Err(_) => None,
                };
                complete(state, drag, received);
                return Ok(PostAction::Remove);
            }
        },
    )?;
    let timeout = handle.insert_source(Timer::from_duration(TRANSFER_TIMEOUT), {
        let handle = handle.clone();
        move |_, _, state| {
            if let Some(transfer) = complete(state, drag, None) {
                handle.remove(transfer.reader);
            }
            TimeoutAction::Drop
        }
    });
    if let Err(error) = timeout {
        handle.remove(reader);
        return Err(error.into());
    }
    source.send(mime, OwnedFd::from(writer));
    let drops = &mut state.frontend_mut().shell_drops;
    drops.transfers.insert(drag, Transfer { source, reader });
    Ok(())
}

fn complete(state: &mut RuntimeState, drag: u64, data: Option<Vec<u8>>) -> Option<Transfer> {
    let drops = &mut state.wayland.as_mut()?.shell_drops;
    let transfer = drops.transfers.remove(&drag)?;
    match data {
        Some(data) => {
            transfer.source.finished();
            drops.send(Event::Data, drag, &data);
        }
        None => {
            warn!("a drop on the shell was too large or never arrived");
            transfer.source.cancel();
            drops.send(Event::Data, drag, &[]);
        }
    }
    Some(transfer)
}

pub(crate) fn synchronize_shell_drops(
    runtime: &mut FlutterRuntime,
    state: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    let reply = runtime.shell_drop_reply.take();
    let Some(frontend) = state.wayland.as_mut() else {
        return Ok(());
    };
    if let Some(reply) = reply {
        frontend.shell_drops.reply(reply);
    }
    while let Some(event) = frontend.shell_drops.events.pop_front() {
        runtime.send_shell_drop_event(EVENT_CHANNEL, &event)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TestSource(Arc<AtomicUsize>, DndAction);

    impl IsAlive for TestSource {
        fn alive(&self) -> bool {
            true
        }
    }

    impl Source for TestSource {
        fn metadata(&self) -> Option<SourceMetadata> {
            Some(SourceMetadata {
                mime_types: vec!["text/uri-list".to_owned()],
                dnd_actions: std::iter::once(self.1).collect(),
            })
        }
        fn choose_action(&self, _action: DndAction) {}
        fn send(&self, _mime_type: &str, _fd: OwnedFd) {}
        fn drop_performed(&self) {}
        fn cancel(&self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
        fn finished(&self) {}
    }

    fn reply(drag: u64, mime: &str) -> ShellDropReply {
        ShellDropReply {
            drag,
            mime: Some(mime.to_owned()),
        }
    }

    #[test]
    fn a_drag_the_shell_accepts_is_not_cancelled_on_release() {
        let cancelled = Arc::new(AtomicUsize::new(0));
        let mut drops = ShellDrops::default();
        let source = drops.start(TestSource(Arc::clone(&cancelled), DndAction::Copy));
        drops.reply(reply(1, "text/uri-list"));
        source.cancel();
        assert_eq!(cancelled.load(Ordering::Relaxed), 0);

        // A window under the pointer takes the drag away from the shell.
        source.accepted(None);
        source.cancel();
        assert_eq!(cancelled.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn only_the_current_drag_and_its_own_types_are_accepted() {
        let mut drops = ShellDrops::default();
        let source = drops.start(TestSource(Arc::default(), DndAction::Copy));
        drops.reply(reply(1, "image/png"));
        drops.reply(reply(2, "text/uri-list"));
        assert!(source.accepted.lock().unwrap().is_none());
    }

    #[test]
    fn a_drag_that_cannot_be_copied_is_not_offered() {
        let mut drops = ShellDrops::default();
        drops.start(TestSource(Arc::default(), DndAction::Move));
        assert!(drops.events.is_empty());
    }
}
