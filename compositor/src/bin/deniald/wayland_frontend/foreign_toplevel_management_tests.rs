//! Protocol and state tests for `zwlr_foreign_toplevel_management_v1`.

use super::*;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use denial_core::topology::{OutputId, OutputTransform};
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::wayland_server::Display;
use smithay::utils::{Rectangle, Size};
use smithay::wayland::output::OutputManagerState;

use super::super::handlers::DenialClientState;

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

fn make_output(display: &DisplayHandle, id: u64, name: &str) -> WaylandOutput {
    let output = Output::new(
        name.to_owned(),
        PhysicalProperties {
            size: (600, 340).into(),
            subpixel: Subpixel::Unknown,
            make: "Denial".to_owned(),
            model: "Test".to_owned(),
            serial_number: name.to_owned(),
        },
    );
    let mode = Mode {
        size: (1920, 1080).into(),
        refresh: 60_000,
    };
    output.change_current_state(
        Some(mode),
        None,
        Some(Scale::Integer(1)),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);
    let global = output.create_global::<RuntimeState>(display);
    WaylandOutput {
        id: OutputId(id),
        connector: name.to_owned(),
        transform: OutputTransform::Normal,
        output,
        global,
        logical_geometry: Rectangle::new((0, 0).into(), (1920, 1080).into()),
        status_inset: super::super::status_bar::USUAL_HEIGHT,
        capture_source: Rectangle::from_size((1920, 1080).into()),
        capture_size: Size::from((1920, 1080)),
        powered: true,
        client_powered: true,
    }
}

#[test]
fn state_encoding_gates_fullscreen_on_version_2() {
    let all = ForeignToplevelStates {
        maximized: true,
        minimized: true,
        activated: true,
        fullscreen: true,
    };
    let decode = |bytes: Vec<u8>| -> Vec<u32> {
        bytes
            .chunks_exact(4)
            .map(|chunk| u32::from_ne_bytes(chunk.try_into().unwrap()))
            .collect()
    };

    assert_eq!(
        decode(all.encode(1)),
        vec![
            ForeignState::Maximized as u32,
            ForeignState::Minimized as u32,
            ForeignState::Activated as u32,
        ]
    );
    assert_eq!(
        decode(all.encode(2)),
        vec![
            ForeignState::Maximized as u32,
            ForeignState::Minimized as u32,
            ForeignState::Activated as u32,
            ForeignState::Fullscreen as u32,
        ]
    );
    assert_eq!(decode(all.encode(3)), decode(all.encode(2)));
    assert!(ForeignToplevelStates::default().encode(3).is_empty());
}

#[test]
fn workspace_visibility_hides_inactive_and_preserves_minimized_and_pinned() {
    let dp1 = OutputId(1);
    let dp2 = OutputId(2);
    let connected = |id: OutputId| id == dp1 || id == dp2;
    let active_ws = |id: OutputId| if id == dp1 { 1 } else { 2 };

    // Window on active workspace of DP-1 is visible on DP-1.
    assert_eq!(
        resolve_visible_outputs(
            false,
            false,
            true,
            None,
            Some((dp1, 1)),
            None,
            Some(dp1),
            connected,
            active_ws,
        ),
        vec![dp1]
    );

    // Window on inactive workspace of DP-1 leaves all outputs (Sway model).
    assert!(
        resolve_visible_outputs(
            false,
            false,
            true,
            None,
            Some((dp1, 2)),
            None,
            Some(dp1),
            connected,
            active_ws,
        )
        .is_empty()
    );

    // Floating window on inactive workspace also leaves all outputs.
    assert!(
        resolve_visible_outputs(
            false,
            false,
            true,
            None,
            None,
            Some((dp2, 1)),
            Some(dp2),
            connected,
            active_ws,
        )
        .is_empty()
    );

    // Pinned window stays visible even when its workspace is inactive.
    assert_eq!(
        resolve_visible_outputs(
            false,
            true,
            true,
            None,
            None,
            Some((dp1, 2)),
            Some(dp1),
            connected,
            active_ws,
        ),
        vec![dp1]
    );

    // Disabling workspaces makes every window visible on its output.
    assert_eq!(
        resolve_visible_outputs(
            false,
            false,
            false,
            None,
            None,
            Some((dp1, 2)),
            Some(dp1),
            connected,
            active_ws,
        ),
        vec![dp1]
    );

    // Minimized window reports its preferred output (while State::Minimized tells
    // watchers like waywallen to exclude it from occupancy).
    assert_eq!(
        resolve_visible_outputs(
            true,
            false,
            true,
            Some(dp2),
            None,
            None,
            Some(dp1),
            connected,
            active_ws,
        ),
        vec![dp2]
    );

    // Disconnected output is filtered out.
    assert!(
        resolve_visible_outputs(
            false,
            false,
            true,
            None,
            Some((OutputId(99), 1)),
            None,
            None,
            connected,
            active_ws,
        )
        .is_empty()
    );
}

#[test]
fn manager_stop_emits_finished_event() {
    let mut display = Display::<RuntimeState>::new().unwrap();
    let mut handle = display.handle();
    let _foreign = ForeignToplevelManagement::new(&handle);
    let mut state = RuntimeState::default();

    let (mut sock, server) = UnixStream::pair().unwrap();
    sock.set_nonblocking(true).unwrap();
    handle
        .insert_client(server, Arc::new(DenialClientState::default()))
        .unwrap();

    // wl_display.get_registry(2)
    sock.write_all(&encode_message(1, 1, &[2])).unwrap();
    display.dispatch_clients(&mut state).unwrap();
    let globals = registry_globals(&read_events(&mut display, &mut sock), 2);
    let (name, _, version) = globals
        .into_iter()
        .find(|(_, iface, _)| iface == "zwlr_foreign_toplevel_manager_v1")
        .expect("zwlr_foreign_toplevel_manager_v1 advertised");
    assert_eq!(version, 3);

    // Bind manager as object 3, then send stop (opcode 0).
    let mut bind = vec![name];
    bind.extend(encode_string("zwlr_foreign_toplevel_manager_v1"));
    bind.extend([version, 3]);
    sock.write_all(&encode_message(2, 0, &bind)).unwrap();
    sock.write_all(&encode_message(3, 0, &[])).unwrap();
    display.dispatch_clients(&mut state).unwrap();

    let events = read_events(&mut display, &mut sock);
    // zwlr_foreign_toplevel_manager_v1.finished is opcode 1 on object 3.
    assert!(
        events
            .iter()
            .any(|event| event[0] == 3 && (event[1] & 0xffff) == 1),
        "expected manager.finished event, got {events:?}"
    );
}

#[test]
fn output_membership_diff_enters_leaves_and_deduplicates() {
    let mut display = Display::<RuntimeState>::new().unwrap();
    let mut handle = display.handle();
    let _output_mgr = OutputManagerState::new();
    let _foreign = ForeignToplevelManagement::new(&handle);
    let mut state = RuntimeState::default();

    let out_a = make_output(&handle, 1, "DP-1");
    let out_b = make_output(&handle, 2, "HDMI-A-1");
    let outputs = [out_a, out_b];

    let (mut sock, server) = UnixStream::pair().unwrap();
    sock.set_nonblocking(true).unwrap();
    let client = handle
        .insert_client(server, Arc::new(DenialClientState::default()))
        .unwrap();

    // Discover globals and bind both wl_outputs as objects 3 and 4, and
    // zwlr_foreign_toplevel_manager_v1 as object 5.
    sock.write_all(&encode_message(1, 1, &[2])).unwrap();
    display.dispatch_clients(&mut state).unwrap();
    let globals = registry_globals(&read_events(&mut display, &mut sock), 2);
    let wl_output_globals: Vec<(u32, u32)> = globals
        .iter()
        .filter(|(_, iface, _)| iface == "wl_output")
        .map(|(name, _, ver)| (*name, *ver))
        .collect();
    assert_eq!(wl_output_globals.len(), 2);

    for (idx, (name, ver)) in wl_output_globals.iter().enumerate() {
        let mut bind = vec![*name];
        bind.extend(encode_string("wl_output"));
        bind.extend([*ver, 3 + idx as u32]);
        sock.write_all(&encode_message(2, 0, &bind)).unwrap();
    }
    let (mgr_name, _, mgr_ver) = globals
        .iter()
        .find(|(_, iface, _)| iface == "zwlr_foreign_toplevel_manager_v1")
        .unwrap();
    let mut bind_mgr = vec![*mgr_name];
    bind_mgr.extend(encode_string("zwlr_foreign_toplevel_manager_v1"));
    bind_mgr.extend([*mgr_ver, 5]);
    sock.write_all(&encode_message(2, 0, &bind_mgr)).unwrap();
    display.dispatch_clients(&mut state).unwrap();
    let _ = read_events(&mut display, &mut sock);

    // Create a server-side foreign toplevel handle for this client.
    let toplevel = client
        .create_resource::<ZwlrForeignToplevelHandleV1, _, RuntimeState>(
            &handle,
            3,
            ForeignToplevelHandleUserData {
                root: ObjectId::null(),
            },
        )
        .unwrap();
    let handle_id = toplevel.id().protocol_id();
    let mut entered = Vec::new();

    // 1. Enter DP-1.
    assert!(send_output_membership_diff(
        &toplevel,
        &mut entered,
        &[OutputId(1)],
        &outputs,
        &client,
    ));
    let events = read_events(&mut display, &mut sock);
    // output_enter is opcode 2 on zwlr_foreign_toplevel_handle_v1.
    let enter_args: Vec<u32> = events
        .iter()
        .filter(|e| e[0] == handle_id && (e[1] & 0xffff) == 2)
        .map(|e| e[2])
        .collect();
    assert_eq!(enter_args, vec![3]);

    // 2. Repeating with DP-1 emits nothing.
    assert!(!send_output_membership_diff(
        &toplevel,
        &mut entered,
        &[OutputId(1)],
        &outputs,
        &client,
    ));
    assert!(read_events(&mut display, &mut sock).is_empty());

    // 3. Leaving to an inactive workspace emits output_leave (opcode 3).
    assert!(send_output_membership_diff(
        &toplevel,
        &mut entered,
        &[],
        &outputs,
        &client,
    ));
    let events = read_events(&mut display, &mut sock);
    let leave_args: Vec<u32> = events
        .iter()
        .filter(|e| e[0] == handle_id && (e[1] & 0xffff) == 3)
        .map(|e| e[2])
        .collect();
    assert_eq!(leave_args, vec![3]);

    // 4. Re-entering on HDMI-A-1 emits output_enter(4).
    assert!(send_output_membership_diff(
        &toplevel,
        &mut entered,
        &[OutputId(2)],
        &outputs,
        &client,
    ));
    let events = read_events(&mut display, &mut sock);
    let enter_args: Vec<u32> = events
        .iter()
        .filter(|e| e[0] == handle_id && (e[1] & 0xffff) == 2)
        .map(|e| e[2])
        .collect();
    assert_eq!(enter_args, vec![4]);
}
