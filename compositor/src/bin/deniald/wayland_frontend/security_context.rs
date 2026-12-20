//! `wp_security_context_manager_v1` protocol state and sandboxed listener source.
//!
//! Sandboxes (such as Flatpak) pass a listening AF_UNIX socket and a hangup
//! descriptor to the compositor. Every Wayland client accepted on that listener
//! carries the committed [`SecurityContext`] on its [`DenialClientState`] and is
//! hidden from privileged globals (including `wp_security_context_manager_v1`
//! itself to prevent nesting).

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{
    EventSource, Interest, Mode as PollMode, Poll, PostAction, Readiness, Token, TokenFactory,
};
use smithay::reexports::wayland_protocols::wp::security_context::v1::server::{
    wp_security_context_manager_v1::{self, WpSecurityContextManagerV1},
    wp_security_context_v1::{self, WpSecurityContextV1},
};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::GlobalId,
};
use tracing::{debug, warn};

use super::handlers::{DenialClientState, MAX_WAYLAND_CLIENTS};
use super::{RuntimeState, WaylandFrontend};

const MANAGER_VERSION: u32 = 1;
const MAX_SECURITY_CONTEXT_LISTENERS: usize = MAX_WAYLAND_CLIENTS;

/// Metadata attached by a sandbox engine to every client accepted through its
/// security-context listener.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SecurityContext {
    pub(super) sandbox_engine: Option<String>,
    pub(super) app_id: Option<String>,
    pub(super) instance_id: Option<String>,
}

/// Returns whether `client` did not connect through a `wp_security_context_v1`
/// sandbox listener.
pub(super) fn is_unsandboxed_client(client: &Client) -> bool {
    client
        .get_data::<DenialClientState>()
        .is_none_or(|state| state.security_context.is_none())
}

/// A program on Denial's session socket that is not sandboxed. Connections
/// accepted there carry this state; compositor-owned clients such as
/// Xwayland use separate client data, and sandboxed clients carry a security
/// context.
pub(super) fn is_public_session_client(client: &Client) -> bool {
    client
        .get_data::<DenialClientState>()
        .is_some_and(|state| state.security_context.is_none())
}

pub(super) struct SecurityContextManager {
    _global: GlobalId,
    active_listeners: Arc<AtomicUsize>,
}

impl SecurityContextManager {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        Self {
            _global: display.create_global::<RuntimeState, WpSecurityContextManagerV1, _>(
                MANAGER_VERSION,
                (),
            ),
            active_listeners: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn try_reserve_listener(&self) -> Option<ListenerReservation> {
        self.active_listeners
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                (current < MAX_SECURITY_CONTEXT_LISTENERS).then_some(current + 1)
            })
            .ok()
            .map(|_| ListenerReservation(Arc::clone(&self.active_listeners)))
    }
}

struct ListenerReservation(Arc<AtomicUsize>);

impl Drop for ListenerReservation {
    fn drop(&mut self) {
        let _ = self
            .0
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                Some(current.saturating_sub(1))
            });
    }
}

struct PendingSecurityContext {
    listen_fd: UnixListener,
    close_fd: OwnedFd,
    sandbox_engine: Option<String>,
    app_id: Option<String>,
    instance_id: Option<String>,
}

pub(super) struct SecurityContextUserData(Mutex<Option<PendingSecurityContext>>);

impl SecurityContextUserData {
    fn inert() -> Self {
        Self(Mutex::new(None))
    }
}

struct SecurityContextListenerSource {
    listen_fd: Generic<UnixListener>,
    close_fd: Generic<OwnedFd>,
    _reservation: ListenerReservation,
}

impl SecurityContextListenerSource {
    fn new(
        listen_fd: UnixListener,
        close_fd: OwnedFd,
        reservation: ListenerReservation,
    ) -> io::Result<Self> {
        listen_fd.set_nonblocking(true)?;
        Ok(Self {
            listen_fd: Generic::new(listen_fd, Interest::READ, PollMode::Level),
            close_fd: Generic::new(close_fd, Interest::READ, PollMode::Level),
            _reservation: reservation,
        })
    }

    fn drain_connections<F: FnMut(UnixStream, &mut ())>(
        socket: &UnixListener,
        callback: &mut F,
    ) -> io::Result<()> {
        loop {
            match socket.accept() {
                Ok((stream, _)) => callback(stream, &mut ()),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                            | io::ErrorKind::ConnectionAborted
                    ) =>
                {
                    if error.kind() == io::ErrorKind::WouldBlock {
                        break;
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

impl EventSource for SecurityContextListenerSource {
    type Event = UnixStream;
    type Metadata = ();
    type Ret = ();
    type Error = io::Error;

    fn process_events<F: FnMut(Self::Event, &mut ())>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: F,
    ) -> io::Result<PostAction> {
        self.listen_fd.process_events(readiness, token, |_, socket| {
            Self::drain_connections(socket, &mut callback)?;
            Ok(PostAction::Continue)
        })?;

        let mut closing = false;
        self.close_fd.process_events(readiness, token, |_, _| {
            closing = true;
            Ok(PostAction::Remove)
        })?;

        if closing {
            // Drain any client that connected right before close_fd hung up.
            let _ = Self::drain_connections(self.listen_fd.get_ref(), &mut callback);
            Ok(PostAction::Remove)
        } else {
            Ok(PostAction::Continue)
        }
    }

    fn register(&mut self, poll: &mut Poll, token_factory: &mut TokenFactory) -> calloop::Result<()> {
        self.listen_fd.register(poll, token_factory)?;
        if let Err(error) = self.close_fd.register(poll, token_factory) {
            let _ = self.listen_fd.unregister(poll);
            return Err(error);
        }
        Ok(())
    }

    fn reregister(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> calloop::Result<()> {
        self.listen_fd.reregister(poll, token_factory)?;
        self.close_fd.reregister(poll, token_factory)
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        let close_result = self.close_fd.unregister(poll);
        let listen_result = self.listen_fd.unregister(poll);
        close_result.and(listen_result)
    }
}

fn getsockopt_i32(fd: &OwnedFd, option: libc::c_int) -> Option<i32> {
    let mut value: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `value` has length `len` and `getsockopt` writes at most `len` bytes.
    let status = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            option,
            (&raw mut value).cast(),
            &raw mut len,
        )
    };
    (status == 0 && len as usize == std::mem::size_of::<libc::c_int>()).then_some(value)
}

fn is_listening_unix_stream_socket(fd: &OwnedFd) -> bool {
    getsockopt_i32(fd, libc::SO_DOMAIN) == Some(libc::AF_UNIX)
        && getsockopt_i32(fd, libc::SO_TYPE) == Some(libc::SOCK_STREAM)
        && getsockopt_i32(fd, libc::SO_ACCEPTCONN).is_some_and(|listening| listening != 0)
}

impl WaylandFrontend {
    fn register_security_context_listener(
        &mut self,
        listen_fd: UnixListener,
        close_fd: OwnedFd,
        context: SecurityContext,
    ) {
        let Some(reservation) = self.security_context.try_reserve_listener() else {
            warn!(
                limit = MAX_SECURITY_CONTEXT_LISTENERS,
                sandbox_engine = ?context.sandbox_engine,
                app_id = ?context.app_id,
                "discarding security context listener because the listener budget is exhausted"
            );
            return;
        };
        let source = match SecurityContextListenerSource::new(listen_fd, close_fd, reservation) {
            Ok(source) => source,
            Err(error) => {
                warn!(%error, "failed to prepare security context listener");
                return;
            }
        };
        debug!(
            sandbox_engine = ?context.sandbox_engine,
            app_id = ?context.app_id,
            instance_id = ?context.instance_id,
            "registered security context listener"
        );
        if let Err(error) = self
            .loop_handle
            .insert_source(source, move |client_stream, _, state| {
                let Some(frontend) = state.wayland.as_mut() else {
                    warn!("discarding sandboxed Wayland connection without frontend state");
                    return;
                };
                frontend.accept_wayland_client(client_stream, Some(context.clone()));
            })
        {
            warn!(%error, "failed to insert security context listener into event loop");
        }
    }
}

impl GlobalDispatch<WpSecurityContextManagerV1, ()> for RuntimeState {
    fn can_view(client: Client, _data: &()) -> bool {
        is_unsandboxed_client(&client)
    }

    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WpSecurityContextManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WpSecurityContextManagerV1, ()> for RuntimeState {
    fn request(
        _state: &mut Self,
        client: &Client,
        resource: &WpSecurityContextManagerV1,
        request: wp_security_context_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_security_context_manager_v1::Request::CreateListener {
                id,
                listen_fd,
                close_fd,
            } => {
                if !is_unsandboxed_client(client) {
                    data_init.init(id, SecurityContextUserData::inert());
                    resource.post_error(
                        wp_security_context_manager_v1::Error::Nested,
                        "nested security contexts are forbidden",
                    );
                    return;
                }
                if !is_listening_unix_stream_socket(&listen_fd) {
                    data_init.init(id, SecurityContextUserData::inert());
                    resource.post_error(
                        wp_security_context_manager_v1::Error::InvalidListenFd,
                        "listen_fd is not a listening AF_UNIX stream socket",
                    );
                    return;
                }
                let data = SecurityContextUserData(Mutex::new(Some(PendingSecurityContext {
                    listen_fd: UnixListener::from(listen_fd),
                    close_fd,
                    sandbox_engine: None,
                    app_id: None,
                    instance_id: None,
                })));
                data_init.init(id, data);
            }
            wp_security_context_manager_v1::Request::Destroy => {}
            _ => unreachable!(),
        }
    }
}

impl Dispatch<WpSecurityContextV1, SecurityContextUserData> for RuntimeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpSecurityContextV1,
        request: wp_security_context_v1::Request,
        data: &SecurityContextUserData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, wp_security_context_v1::Request::Destroy) {
            let mut guard = data
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.take();
            return;
        }

        let mut guard = data
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(pending) = guard.as_mut() else {
            resource.post_error(
                wp_security_context_v1::Error::AlreadyUsed,
                "security context has already been committed",
            );
            return;
        };

        match request {
            wp_security_context_v1::Request::SetSandboxEngine { name } => {
                if pending.sandbox_engine.is_some() {
                    resource.post_error(
                        wp_security_context_v1::Error::AlreadySet,
                        "sandbox engine has already been set",
                    );
                    return;
                }
                pending.sandbox_engine = Some(name);
            }
            wp_security_context_v1::Request::SetAppId { app_id } => {
                if pending.app_id.is_some() {
                    resource.post_error(
                        wp_security_context_v1::Error::AlreadySet,
                        "application id has already been set",
                    );
                    return;
                }
                pending.app_id = Some(app_id);
            }
            wp_security_context_v1::Request::SetInstanceId { instance_id } => {
                if pending.instance_id.is_some() {
                    resource.post_error(
                        wp_security_context_v1::Error::AlreadySet,
                        "instance id has already been set",
                    );
                    return;
                }
                pending.instance_id = Some(instance_id);
            }
            wp_security_context_v1::Request::Commit => {
                let pending = guard.take().expect("checked Some above");
                drop(guard);
                let context = SecurityContext {
                    sandbox_engine: pending.sandbox_engine,
                    app_id: pending.app_id,
                    instance_id: pending.instance_id,
                };
                if let Some(frontend) = state.wayland.as_mut() {
                    frontend.register_security_context_listener(
                        pending.listen_fd,
                        pending.close_fd,
                        context,
                    );
                }
            }
            wp_security_context_v1::Request::Destroy => unreachable!(),
            _ => unreachable!(),
        }
    }
}

#[cfg(test)]
#[path = "security_context_tests.rs"]
mod tests;
