//! Protocol tests for `wp_security_context_manager_v1` and sandbox global gating.

use super::*;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use smithay::reexports::calloop::EventLoop;
use smithay::reexports::wayland_server::Display;
use smithay::wayland::compositor::CompositorState;
use smithay::wayland::foreign_toplevel_list::ForeignToplevelListState;
use smithay::wayland::selection::ext_data_control::DataControlState as ExtDataControlState;
use smithay::wayland::selection::wlr_data_control::DataControlState as WlrDataControlState;
use smithay::wayland::shell::wlr_layer::WlrLayerShellState;

use super::super::ambient;
use super::super::exact_placement;
use super::super::foreign_toplevel::ForeignToplevelManagement;
use super::super::gamma_control::GammaControlManager;
use super::super::input::virtual_pointer::VirtualPointers;
use super::super::input_method::InputMethodManager;
use super::super::output_power::OutputPowerManager;
use super::super::pet;
use super::super::screencopy::ScreencopyManager;
use super::super::widget;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

fn temp_socket_path(label: &str) -> PathBuf {
    let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "denial-secctx-{label}-{}-{id}.sock",
        std::process::id()
    ))
}

fn pipe_fds() -> (OwnedFd, OwnedFd) {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` has space for two file descriptors.
    assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
    // SAFETY: `pipe2` returned two newly opened, owned descriptors.
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}

fn encode_string(text: &str) -> Vec<u32> {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    let len = bytes.len() as u32;
    bytes.resize(bytes.len().div_ceil(4) * 4, 0);
    std::iter::once(len)
        .chain(
            bytes
                .chunks_exact(4)
                .map(|word| u32::from_ne_bytes(word.try_into().unwrap())),
        )
        .collect()
}

fn decode_string(words: &[u32]) -> String {
    let len = words[0] as usize;
    let bytes: Vec<u8> = words[1..]
        .iter()
        .flat_map(|word| word.to_ne_bytes())
        .take(len)
        .collect();
    let text = bytes.strip_suffix(&[0]).expect("wire strings end in NUL");
    String::from_utf8(text.to_vec()).unwrap()
}

fn encode_message(object: u32, opcode: u32, args: &[u32]) -> Vec<u8> {
    let header = ((8 + args.len() as u32 * 4) << 16) | opcode;
    let mut bytes = Vec::with_capacity(8 + args.len() * 4);
    for word in [object, header].iter().chain(args) {
        bytes.extend_from_slice(&word.to_ne_bytes());
    }
    bytes
}

fn send_with_fds(stream: &UnixStream, payload: &[u8], fds: &[libc::c_int]) {
    let mut iov = libc::iovec {
        iov_base: payload.as_ptr().cast_mut().cast(),
        iov_len: payload.len(),
    };
    let fd_bytes = std::mem::size_of_val(fds);
    // SAFETY: `CMSG_SPACE` is a pure size calculation.
    let cmsg_space = unsafe { libc::CMSG_SPACE(fd_bytes as u32) } as usize;
    let mut cmsg_buf = vec![0u8; cmsg_space];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &raw mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr().cast();
    msg.msg_controllen = cmsg_space;

    // SAFETY: `msg` has valid `msg_control` storage of size `cmsg_space`.
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&raw const msg);
        assert!(!cmsg.is_null());
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(fd_bytes as u32) as _;
        std::ptr::copy_nonoverlapping(fds.as_ptr().cast::<u8>(), libc::CMSG_DATA(cmsg), fd_bytes);
        let sent = libc::sendmsg(stream.as_raw_fd(), &raw const msg, 0);
        assert_eq!(sent as usize, payload.len());
    }
}

fn read_events(display: &mut Display<RuntimeState>, socket: &mut UnixStream) -> Vec<Vec<u32>> {
    display.flush_clients().unwrap();
    let mut bytes = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match socket.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&buf[..n]),
            Err(error) if error.kind() == ErrorKind::WouldBlock => break,
            Err(error) => panic!("reading protocol events: {error}"),
        }
    }
    let words: Vec<u32> = bytes
        .chunks_exact(4)
        .map(|chunk| u32::from_ne_bytes(chunk.try_into().unwrap()))
        .collect();
    let mut events = Vec::new();
    let mut offset = 0;
    while offset < words.len() {
        let len = (words[offset + 1] >> 16) as usize / 4;
        assert!(len >= 2 && offset + len <= words.len());
        events.push(words[offset..offset + len].to_vec());
        offset += len;
    }
    events
}

fn registry_globals(events: &[Vec<u32>], registry_id: u32) -> Vec<(u32, String, u32)> {
    events
        .iter()
        .filter(|event| event[0] == registry_id && (event[1] & 0xffff) == 0)
        .map(|event| {
            let name = event[2];
            let iface = decode_string(&event[3..]);
            let version = *event.last().unwrap();
            (name, iface, version)
        })
        .collect()
}

fn display_errors(events: &[Vec<u32>]) -> Vec<(u32, u32)> {
    events
        .iter()
        .filter(|event| event[0] == 1 && (event[1] & 0xffff) == 0)
        .map(|event| (event[2], event[3]))
        .collect()
}

fn make_client_state(uid: u32, security_context: Option<SecurityContext>) -> Arc<DenialClientState> {
    let mut state = DenialClientState::default();
    state.peer_uid = Some(uid);
    state.security_context = security_context;
    Arc::new(state)
}

#[test]
fn validates_listening_unix_stream_socket() {
    let path = temp_socket_path("validate");
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let listener_fd: OwnedFd = listener.into();
    assert!(is_listening_unix_stream_socket(&listener_fd));
    let _ = std::fs::remove_file(&path);

    let (pipe_r, _pipe_w) = pipe_fds();
    assert!(!is_listening_unix_stream_socket(&pipe_r));

    let (stream_a, _stream_b) = UnixStream::pair().unwrap();
    let stream_fd: OwnedFd = stream_a.into();
    assert!(!is_listening_unix_stream_socket(&stream_fd));

    let (dgram_a, _dgram_b) = UnixDatagram::pair().unwrap();
    let dgram_fd: OwnedFd = dgram_a.into();
    assert!(!is_listening_unix_stream_socket(&dgram_fd));
}

#[test]
fn sandboxed_clients_are_hidden_from_privileged_globals() {
    let mut display = Display::<RuntimeState>::new().unwrap();
    let mut handle = display.handle();

    let _compositor = CompositorState::new_v6::<RuntimeState>(&handle);
    let _secctx = SecurityContextManager::new(&handle);
    let _foreign = ForeignToplevelManagement::new(&handle);
    let _screencopy = ScreencopyManager::new(&handle);
    let _layer = WlrLayerShellState::new_with_filter::<RuntimeState, _>(&handle, is_unsandboxed_client);
    let _ext_data = ExtDataControlState::new::<RuntimeState, _>(&handle, None, is_unsandboxed_client);
    let _wlr_data = WlrDataControlState::new::<RuntimeState, _>(&handle, None, is_unsandboxed_client);
    let _gamma = GammaControlManager::new(&handle);
    let _power = OutputPowerManager::new(&handle);
    let _im = InputMethodManager::new(&handle);
    let _virtual_pointers = VirtualPointers::new(&handle, true);
    let _ftl_list = ForeignToplevelListState::new_with_filter::<RuntimeState>(&handle, is_unsandboxed_client);
    ambient::init(&handle);
    exact_placement::init(&handle);
    pet::init(&handle);
    widget::init(&handle);
    crate::user_verify::init(&handle);
    crate::fingerprint_verify::init(&handle);

    // SAFETY: getuid has no preconditions.
    let session_uid = unsafe { libc::getuid() };
    let mut state = RuntimeState::default();

    let privileged = [
        "wp_security_context_manager_v1",
        "zwlr_foreign_toplevel_manager_v1",
        "zwlr_screencopy_manager_v1",
        "ext_image_copy_capture_manager_v1",
        "ext_output_image_capture_source_manager_v1",
        "ext_foreign_toplevel_image_capture_source_manager_v1",
        "ext_foreign_toplevel_list_v1",
        "zwlr_layer_shell_v1",
        "ext_data_control_manager_v1",
        "zwlr_data_control_manager_v1",
        "zwlr_gamma_control_manager_v1",
        "zwlr_output_power_manager_v1",
        "zwp_virtual_keyboard_manager_v1",
        "zwp_input_method_manager_v2",
        "zwlr_virtual_pointer_manager_v1",
        "denial_ambient_manager_v1",
        "denial_exact_placement_manager_v1",
        "denial_pet_manager_v1",
        "denial_widget_manager_v1",
        "denial_user_verifier_v1",
        "denial_fingerprint_verifier_v1",
    ];

    // Unsandboxed session client sees both core and privileged globals.
    let (mut host_sock, host_server) = UnixStream::pair().unwrap();
    host_sock.set_nonblocking(true).unwrap();
    handle
        .insert_client(host_server, make_client_state(session_uid, None))
        .unwrap();
    host_sock.write_all(&encode_message(1, 1, &[2])).unwrap();
    display.dispatch_clients(&mut state).unwrap();
    let host_globals: Vec<String> = registry_globals(&read_events(&mut display, &mut host_sock), 2)
        .into_iter()
        .map(|(_, iface, _)| iface)
        .collect();
    assert!(host_globals.iter().any(|iface| iface == "wl_compositor"));
    for iface in privileged {
        assert!(
            host_globals.iter().any(|name| name == iface),
            "unsandboxed client missing expected global {iface}"
        );
    }

    // Sandboxed client sees wl_compositor, but none of the privileged globals.
    let (mut sandbox_sock, sandbox_server) = UnixStream::pair().unwrap();
    sandbox_sock.set_nonblocking(true).unwrap();
    handle
        .insert_client(
            sandbox_server,
            make_client_state(
                session_uid,
                Some(SecurityContext {
                    sandbox_engine: Some("org.flatpak".to_owned()),
                    app_id: Some("org.example.App".to_owned()),
                    instance_id: Some("42".to_owned()),
                }),
            ),
        )
        .unwrap();
    sandbox_sock.write_all(&encode_message(1, 1, &[2])).unwrap();
    display.dispatch_clients(&mut state).unwrap();
    let sandbox_globals: Vec<String> =
        registry_globals(&read_events(&mut display, &mut sandbox_sock), 2)
            .into_iter()
            .map(|(_, iface, _)| iface)
            .collect();
    assert!(sandbox_globals.iter().any(|iface| iface == "wl_compositor"));
    for iface in privileged {
        assert!(
            !sandbox_globals.iter().any(|name| name == iface),
            "sandboxed client unexpectedly saw privileged global {iface}"
        );
    }
}

/// `automation.protocols` decides whether programs that connect see the
/// virtual pointer global; sandboxed programs never do.
#[test]
fn the_virtual_pointer_global_follows_the_automation_setting() {
    let mut display = Display::<RuntimeState>::new().unwrap();
    let mut handle = display.handle();
    let virtual_pointers = VirtualPointers::new(&handle, false);
    // SAFETY: getuid has no preconditions.
    let session_uid = unsafe { libc::getuid() };
    let mut state = RuntimeState::default();
    let mut sees_it = |security_context: Option<SecurityContext>| {
        let (mut socket, server) = UnixStream::pair().unwrap();
        socket.set_nonblocking(true).unwrap();
        handle
            .insert_client(server, make_client_state(session_uid, security_context))
            .unwrap();
        socket.write_all(&encode_message(1, 1, &[2])).unwrap();
        display.dispatch_clients(&mut state).unwrap();
        registry_globals(&read_events(&mut display, &mut socket), 2)
            .into_iter()
            .any(|(_, iface, _)| iface == "zwlr_virtual_pointer_manager_v1")
    };
    let sandboxed = || {
        Some(SecurityContext {
            sandbox_engine: Some("org.flatpak".to_owned()),
            app_id: Some("org.example.App".to_owned()),
            instance_id: Some("7".to_owned()),
        })
    };
    assert!(!sees_it(None));
    virtual_pointers.offer(true);
    assert!(sees_it(None));
    assert!(!sees_it(sandboxed()));
    virtual_pointers.offer(false);
    assert!(!sees_it(None));
}

fn bind_security_context_manager(
    display: &mut Display<RuntimeState>,
    state: &mut RuntimeState,
    socket: &mut UnixStream,
    registry_id: u32,
    manager_id: u32,
) {
    socket
        .write_all(&encode_message(1, 1, &[registry_id]))
        .unwrap();
    display.dispatch_clients(state).unwrap();
    let events = read_events(display, socket);
    let (name, _, version) = registry_globals(&events, registry_id)
        .into_iter()
        .find(|(_, iface, _)| iface == "wp_security_context_manager_v1")
        .expect("wp_security_context_manager_v1 advertised");
    let mut bind = vec![name];
    bind.extend(encode_string("wp_security_context_manager_v1"));
    bind.extend([version, manager_id]);
    socket
        .write_all(&encode_message(registry_id, 0, &bind))
        .unwrap();
    display.dispatch_clients(state).unwrap();
}

#[test]
fn protocol_errors_for_invalid_listen_fd_already_set_and_already_used() {
    // 1. Passing a pipe as listen_fd triggers InvalidListenFd (1).
    {
        let mut display = Display::<RuntimeState>::new().unwrap();
        let mut handle = display.handle();
        let _manager = SecurityContextManager::new(&handle);
        let mut state = RuntimeState::default();
        let (mut sock, server) = UnixStream::pair().unwrap();
        sock.set_nonblocking(true).unwrap();
        handle
            .insert_client(server, make_client_state(1000, None))
            .unwrap();
        bind_security_context_manager(&mut display, &mut state, &mut sock, 2, 3);

        let (bad_listen, _bad_listen_w) = pipe_fds();
        let (close_r, _close_w) = pipe_fds();
        // create_listener (opcode 1): new_id=4, listen_fd, close_fd
        let msg = encode_message(3, 1, &[4]);
        send_with_fds(&sock, &msg, &[bad_listen.as_raw_fd(), close_r.as_raw_fd()]);
        display.dispatch_clients(&mut state).unwrap();
        let errors = display_errors(&read_events(&mut display, &mut sock));
        assert_eq!(
            errors,
            vec![(3, wp_security_context_manager_v1::Error::InvalidListenFd as u32)]
        );
    }

    // 2. Setting sandbox_engine twice triggers AlreadySet (2).
    {
        let mut display = Display::<RuntimeState>::new().unwrap();
        let mut handle = display.handle();
        let _manager = SecurityContextManager::new(&handle);
        let mut state = RuntimeState::default();
        let (mut sock, server) = UnixStream::pair().unwrap();
        sock.set_nonblocking(true).unwrap();
        handle
            .insert_client(server, make_client_state(1000, None))
            .unwrap();
        bind_security_context_manager(&mut display, &mut state, &mut sock, 2, 3);

        let path = temp_socket_path("already-set");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let (close_r, _close_w) = pipe_fds();
        let create = encode_message(3, 1, &[4]);
        send_with_fds(&sock, &create, &[listener.as_raw_fd(), close_r.as_raw_fd()]);
        let set_engine = encode_message(4, 1, &encode_string("org.flatpak"));
        sock.write_all(&set_engine).unwrap();
        sock.write_all(&set_engine).unwrap();
        display.dispatch_clients(&mut state).unwrap();
        let errors = display_errors(&read_events(&mut display, &mut sock));
        assert_eq!(
            errors,
            vec![(4, wp_security_context_v1::Error::AlreadySet as u32)]
        );
        let _ = std::fs::remove_file(&path);
    }

    // 3. Setting metadata after commit triggers AlreadyUsed (1).
    {
        let mut display = Display::<RuntimeState>::new().unwrap();
        let mut handle = display.handle();
        let _manager = SecurityContextManager::new(&handle);
        let mut state = RuntimeState::default();
        let (mut sock, server) = UnixStream::pair().unwrap();
        sock.set_nonblocking(true).unwrap();
        handle
            .insert_client(server, make_client_state(1000, None))
            .unwrap();
        bind_security_context_manager(&mut display, &mut state, &mut sock, 2, 3);

        let path = temp_socket_path("already-used");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let (close_r, _close_w) = pipe_fds();
        let create = encode_message(3, 1, &[4]);
        send_with_fds(&sock, &create, &[listener.as_raw_fd(), close_r.as_raw_fd()]);
        // commit (opcode 4), then set_app_id (opcode 2).
        sock.write_all(&encode_message(4, 4, &[])).unwrap();
        sock.write_all(&encode_message(4, 2, &encode_string("org.example.App")))
            .unwrap();
        display.dispatch_clients(&mut state).unwrap();
        let errors = display_errors(&read_events(&mut display, &mut sock));
        assert_eq!(
            errors,
            vec![(4, wp_security_context_v1::Error::AlreadyUsed as u32)]
        );
        let _ = std::fs::remove_file(&path);
    }
}

#[test]
fn listener_source_accepts_connections_and_retires_on_close_fd() {
    let path = temp_socket_path("source");
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let (close_r, close_w) = pipe_fds();

    let active = Arc::new(AtomicUsize::new(1));
    let reservation = ListenerReservation(Arc::clone(&active));
    let source = SecurityContextListenerSource::new(listener, close_r, reservation).unwrap();

    let mut event_loop: EventLoop<usize> = EventLoop::try_new().unwrap();
    let mut accepted = 0usize;
    event_loop
        .handle()
        .insert_source(source, |_stream, _, count| {
            *count += 1;
        })
        .unwrap();

    let _client_a = UnixStream::connect(&path).unwrap();
    let _client_b = UnixStream::connect(&path).unwrap();
    event_loop
        .dispatch(Some(Duration::from_millis(50)), &mut accepted)
        .unwrap();
    assert_eq!(accepted, 2);
    assert_eq!(active.load(Ordering::Relaxed), 1);

    // Closing the write end of close_fd signals hangup and retires the listener.
    drop(close_w);
    event_loop
        .dispatch(Some(Duration::from_millis(50)), &mut accepted)
        .unwrap();
    assert_eq!(active.load(Ordering::Relaxed), 0);

    let _ = std::fs::remove_file(&path);
}
