//! ext-foreign-toplevel-list over an isolated protocol connection: no
//! compositor session, renderer or client library.

use super::*;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_wm_base::XdgWmBase;
use smithay::reexports::wayland_server::backend::ClientData;
use smithay::reexports::wayland_server::protocol::wl_compositor::WlCompositor;
use smithay::reexports::wayland_server::protocol::wl_seat;
use smithay::reexports::wayland_server::{Client, Display};
use smithay::utils::Serial;
use smithay::wayland::GlobalData;
use smithay::wayland::compositor::{
    CompositorClientState, CompositorHandler, CompositorState, with_states,
};
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
    XdgToplevelSurfaceData, XdgWmBaseUserData,
};
use std::io::ErrorKind;

use super::super::managed_window::protocol_text;

struct TestCompositor {
    compositor: CompositorState,
    xdg_shell: XdgShellState,
    toplevels: ForeignToplevelListState,
    toplevel: Option<ToplevelSurface>,
}

#[derive(Default)]
struct TestClient(CompositorClientState);
impl ClientData for TestClient {}

impl CompositorHandler for TestCompositor {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<TestClient>().unwrap().0
    }

    fn commit(&mut self, _: &WlSurface) {}
}

impl XdgShellHandler for TestCompositor {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.toplevel = Some(surface);
    }

    fn new_popup(&mut self, _: PopupSurface, _: PositionerState) {
        unreachable!()
    }

    fn grab(&mut self, _: PopupSurface, _: wl_seat::WlSeat, _: Serial) {
        unreachable!()
    }

    fn reposition_request(&mut self, _: PopupSurface, _: PositionerState, _: u32) {
        unreachable!()
    }
}

impl ForeignToplevelListHandler for TestCompositor {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.toplevels
    }
}

smithay::delegate_dispatch2!(TestCompositor);

const REGISTRY: u32 = 5;
const LIST: u32 = 6;
const LIST_INTERFACE: &str = "ext_foreign_toplevel_list_v1";

struct Fixture {
    display: Display<TestCompositor>,
    state: TestCompositor,
    socket: UnixStream,
}

impl Fixture {
    fn new() -> Self {
        let display = Display::new().unwrap();
        let mut handle = display.handle();
        let state = TestCompositor {
            compositor: CompositorState::new::<TestCompositor>(&handle),
            xdg_shell: XdgShellState::new::<TestCompositor>(&handle),
            toplevels: ForeignToplevelListState::new::<TestCompositor>(&handle),
            toplevel: None,
        };
        let (socket, server) = UnixStream::pair().unwrap();
        socket.set_nonblocking(true).unwrap();
        let client = handle
            .insert_client(server, Arc::new(TestClient::default()))
            .unwrap();
        let compositor = client
            .create_resource::<WlCompositor, _, TestCompositor>(&handle, 6, GlobalData)
            .unwrap();
        let shell = client
            .create_resource::<XdgWmBase, _, TestCompositor>(
                &handle,
                1,
                XdgWmBaseUserData::default(),
            )
            .unwrap();
        let mut fixture = Self {
            display,
            state,
            socket,
        };
        // wl_compositor.create_surface(2), xdg_wm_base.get_xdg_surface(3, 2),
        // xdg_surface.get_toplevel(4).
        fixture.request(compositor.id().protocol_id(), 0, &[2]);
        fixture.request(shell.id().protocol_id(), 2, &[3, 2]);
        fixture.request(3, 1, &[4]);
        assert!(fixture.state.toplevel.is_some());
        // wl_display.get_registry(5), then wl_registry.bind the list as 6.
        fixture.request(1, 1, &[REGISTRY]);
        let name = fixture
            .events()
            .iter()
            .filter(|event| event[0] == REGISTRY && event[1] & 0xffff == 0)
            .find(|event| decode_string(&event[3..]) == LIST_INTERFACE)
            .map(|event| event[2])
            .expect("the list global is advertised");
        let mut bind = vec![name];
        bind.extend(encode_string(LIST_INTERFACE));
        bind.extend([1, LIST]);
        fixture.request(REGISTRY, 0, &bind);
        fixture.events();
        fixture
    }

    fn request(&mut self, object: u32, opcode: u32, args: &[u32]) {
        let header = ((8 + args.len() as u32 * 4) << 16) | opcode;
        for word in [object, header].iter().chain(args) {
            self.socket.write_all(&word.to_ne_bytes()).unwrap();
        }
        self.display.dispatch_clients(&mut self.state).unwrap();
    }

    fn events(&mut self) -> Vec<Vec<u32>> {
        self.display.flush_clients().unwrap();
        let mut bytes = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            match self.socket.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => bytes.extend_from_slice(&buffer[..count]),
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => panic!("reading protocol events: {error}"),
            }
        }
        let words: Vec<u32> = bytes
            .chunks_exact(4)
            .map(|word| u32::from_ne_bytes(word.try_into().unwrap()))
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

    fn set_client_title(&self, title: &str) {
        let toplevel = self.state.toplevel.as_ref().unwrap();
        with_states(toplevel.wl_surface(), |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .unwrap()
                .lock()
                .unwrap()
                .title = Some(title.to_owned());
        });
    }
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

/// The title events (ext_foreign_toplevel_handle_v1.title, opcode 2) the
/// client received, for handles the server created.
fn titles(events: &[Vec<u32>]) -> Vec<String> {
    events
        .iter()
        .filter(|event| event[0] >= 0xff00_0000 && event[1] & 0xffff == 2)
        .map(|event| decode_string(&event[2..]))
        .collect()
}

#[test]
fn protocol_text_cuts_at_the_first_nul() {
    assert_eq!(protocol_text("ProtonFixes\0"), "ProtonFixes");
    assert_eq!(protocol_text("a\0b\0c"), "a");
    assert_eq!(protocol_text("\0hidden"), "");
    assert_eq!(protocol_text("plain"), "plain");
    assert_eq!(protocol_text(""), "");
}

#[test]
fn a_title_with_a_nul_is_announced_cut_at_the_nul() {
    let mut fixture = Fixture::new();
    // GE-Proton's ProtonFixes Zenity dialog set this X11 title on the Pad 4;
    // sent as is, wayland-server panicked and the session restarted.
    fixture.set_client_title("ProtonFixes\0");
    let window = Window::new_wayland_window(fixture.state.toplevel.clone().unwrap());

    // The announce path: window metadata straight into the list.
    let (title, app_id) = foreign_toplevel_metadata(&window);
    let handle = fixture
        .state
        .toplevels
        .new_toplevel::<TestCompositor>(title, app_id);
    assert_eq!(handle.title(), "ProtonFixes");
    assert_eq!(titles(&fixture.events()), ["ProtonFixes"]);

    // The update path sends the new title the same way.
    fixture.set_client_title("Proton\0Fixes");
    let (title, _) = foreign_toplevel_metadata(&window);
    handle.send_title(&title);
    handle.send_done();
    assert_eq!(titles(&fixture.events()), ["Proton"]);
}
