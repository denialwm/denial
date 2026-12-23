use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use smithay::reexports::wayland_server::backend::ClientData;
use smithay::reexports::wayland_server::protocol::wl_compositor::WlCompositor;
use smithay::reexports::wayland_server::protocol::wl_subcompositor::WlSubcompositor;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Display, DisplayHandle, Resource};
use smithay::wayland::GlobalData;
use smithay::wayland::compositor::{
    Barrier, CompositorClientState, CompositorHandler, CompositorState, SubsurfaceCachedState,
    add_blocker, get_children, with_states,
};

struct TestCompositor {
    compositor: CompositorState,
    surfaces: Vec<WlSurface>,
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

    fn new_surface(&mut self, surface: &WlSurface) {
        self.surfaces.push(surface.clone());
    }

    fn new_subsurface(&mut self, surface: &WlSurface, parent: &WlSurface) {
        super::track::<Self>(surface, parent);
    }

    fn commit(&mut self, _: &WlSurface) {}
}

smithay::delegate_dispatch2!(TestCompositor);

const DESTROY: u32 = 0;
const SET_POSITION: u32 = 1;
const PLACE_ABOVE: u32 = 2;
const PLACE_BELOW: u32 = 3;
const SET_DESYNC: u32 = 5;
const COMMIT: u32 = 6;

/// A client speaking the wire protocol to Smithay's real surface state,
/// without a session, a display or rendered content.
struct Connection {
    display: Display<TestCompositor>,
    handle: DisplayHandle,
    state: TestCompositor,
    client: Client,
    writer: UnixStream,
    compositor: u32,
    subcompositor: u32,
    next_id: u32,
}

#[derive(Clone)]
struct Surface {
    id: u32,
    server: WlSurface,
}

impl Connection {
    fn new() -> Self {
        let display = Display::<TestCompositor>::new().unwrap();
        let mut handle = display.handle();
        let state = TestCompositor {
            compositor: CompositorState::new::<TestCompositor>(&handle),
            surfaces: Vec::new(),
        };
        let (writer, reader) = UnixStream::pair().unwrap();
        let client = handle
            .insert_client(reader, Arc::new(TestClient::default()))
            .unwrap();
        let compositor = client
            .create_resource::<WlCompositor, _, TestCompositor>(&handle, 6, GlobalData)
            .unwrap();
        let subcompositor = client
            .create_resource::<WlSubcompositor, _, TestCompositor>(&handle, 1, GlobalData)
            .unwrap();
        Self {
            display,
            state,
            client,
            writer,
            compositor: compositor.id().protocol_id(),
            subcompositor: subcompositor.id().protocol_id(),
            handle,
            next_id: 2,
        }
    }

    fn request(&mut self, object: u32, opcode: u32, arguments: &[u32]) {
        let size = 8 + 4 * arguments.len() as u32;
        for word in [object, (size << 16) | opcode].iter().chain(arguments) {
            self.writer.write_all(&word.to_ne_bytes()).unwrap();
        }
        self.display.dispatch_clients(&mut self.state).unwrap();
    }

    fn id(&mut self) -> u32 {
        self.next_id += 1;
        self.next_id - 1
    }

    fn surface(&mut self) -> Surface {
        let id = self.id();
        self.request(self.compositor, 0, &[id]);
        Surface {
            id,
            server: self.state.surfaces.last().unwrap().clone(),
        }
    }

    /// Gives `surface` a new subsurface role under `parent`.
    fn subsurface(&mut self, surface: &Surface, parent: &Surface) -> u32 {
        let role = self.id();
        self.request(self.subcompositor, 1, &[role, surface.id, parent.id]);
        role
    }

    fn set_position(&mut self, role: u32, x: i32, y: i32) {
        self.request(role, SET_POSITION, &[x as u32, y as u32]);
    }

    fn commit(&mut self, surface: &Surface) {
        self.request(surface.id, COMMIT, &[]);
    }
}

fn position(surface: &Surface) -> (i32, i32) {
    with_states(&surface.server, |states| {
        states
            .cached_state
            .get::<SubsurfaceCachedState>()
            .current()
            .location
            .into()
    })
}

/// A parent and its subsurface, both committed, the subsurface at (1, 2).
fn placed(connection: &mut Connection, desync: bool) -> (Surface, Surface, u32) {
    let parent = connection.surface();
    let child = connection.surface();
    let role = connection.subsurface(&child, &parent);
    if desync {
        connection.request(role, SET_DESYNC, &[]);
    }
    connection.set_position(role, 1, 2);
    connection.commit(&child);
    connection.commit(&parent);
    assert_eq!(position(&child), (1, 2));
    (parent, child, role)
}

#[test]
fn a_desynchronized_subsurface_moves_with_its_parents_commit() {
    let mut connection = Connection::new();
    let (parent, child, role) = placed(&mut connection, true);

    connection.set_position(role, 10, -20);
    assert_eq!(position(&child), (1, 2));
    connection.commit(&parent);
    assert_eq!(position(&child), (10, -20));
    // Its next frames stay there.
    connection.commit(&child);
    assert_eq!(position(&child), (10, -20));
}

#[test]
fn a_desynchronized_subsurface_does_not_move_with_its_own_commit() {
    let mut connection = Connection::new();
    let (parent, child, role) = placed(&mut connection, true);

    connection.set_position(role, 10, 20);
    connection.commit(&child);
    connection.commit(&child);
    assert_eq!(position(&child), (1, 2));
    connection.commit(&parent);
    assert_eq!(position(&child), (10, 20));
}

#[test]
fn a_synchronized_subsurface_moves_with_its_parents_commit() {
    let mut connection = Connection::new();
    let (parent, child, role) = placed(&mut connection, false);

    connection.set_position(role, 10, 20);
    connection.commit(&child);
    assert_eq!(position(&child), (1, 2));
    connection.commit(&parent);
    assert_eq!(position(&child), (10, 20));
    // Without a commit of its own too.
    connection.set_position(role, 30, 40);
    connection.commit(&parent);
    assert_eq!(position(&child), (30, 40));
}

#[test]
fn a_position_waits_for_a_synchronized_parents_own_parent() {
    let mut connection = Connection::new();
    let (root, middle, _) = placed(&mut connection, false);
    let leaf = connection.surface();
    let role = connection.subsurface(&leaf, &middle);
    connection.request(role, SET_DESYNC, &[]);
    connection.commit(&middle);
    connection.commit(&root);

    connection.set_position(role, 10, 20);
    connection.commit(&leaf);
    connection.commit(&middle);
    assert_eq!(position(&leaf), (0, 0));
    connection.commit(&root);
    assert_eq!(position(&leaf), (10, 20));
    // The middle surface has not committed this one.
    connection.set_position(role, 30, 40);
    connection.commit(&root);
    assert_eq!(position(&leaf), (10, 20));
}

#[test]
fn a_position_waits_with_its_parents_blocked_commit() {
    let mut connection = Connection::new();
    let (parent, child, role) = placed(&mut connection, true);

    let buffer_ready = Barrier::new(false);
    add_blocker(&parent.server, buffer_ready.clone());
    connection.set_position(role, 10, 20);
    connection.commit(&parent);
    connection.commit(&child);
    assert_eq!(position(&child), (1, 2));
    // Asked after the blocked commit, so not part of it.
    connection.set_position(role, 30, 40);
    connection.commit(&child);

    buffer_ready.signal();
    let client = connection.client.clone();
    client
        .get_data::<TestClient>()
        .unwrap()
        .0
        .blocker_cleared(&mut connection.state, &connection.handle);
    assert_eq!(position(&child), (10, 20));
    connection.commit(&parent);
    assert_eq!(position(&child), (30, 40));
}

#[test]
fn restacking_keeps_each_subsurfaces_position() {
    let mut connection = Connection::new();
    let (parent, first, first_role) = placed(&mut connection, true);
    let second = connection.surface();
    let second_role = connection.subsurface(&second, &parent);
    connection.request(second_role, SET_DESYNC, &[]);
    connection.set_position(second_role, 5, 6);
    connection.commit(&parent);
    let order = || get_children(&parent.server);
    assert_eq!(order(), [first.server.clone(), second.server.clone()]);

    connection.request(second_role, PLACE_BELOW, &[first.id]);
    connection.set_position(first_role, 10, 20);
    connection.commit(&parent);
    assert_eq!(order(), [second.server.clone(), first.server.clone()]);
    assert_eq!((position(&first), position(&second)), ((10, 20), (5, 6)));

    connection.request(second_role, PLACE_ABOVE, &[first.id]);
    connection.set_position(second_role, 7, 8);
    connection.commit(&parent);
    assert_eq!(order(), [first.server.clone(), second.server.clone()]);
    assert_eq!((position(&first), position(&second)), ((10, 20), (7, 8)));
}

#[test]
fn a_new_role_forgets_the_old_position() {
    let mut connection = Connection::new();
    let (parent, child, role) = placed(&mut connection, true);

    connection.request(role, DESTROY, &[]);
    connection.commit(&parent);
    let role = connection.subsurface(&child, &parent);
    connection.request(role, SET_DESYNC, &[]);
    connection.commit(&child);
    assert_eq!(position(&child), (0, 0));
    // Shown before its parent commits, it is already where it asked to be.
    connection.set_position(role, 10, 20);
    connection.commit(&child);
    assert_eq!(position(&child), (10, 20));
    connection.commit(&parent);
    assert_eq!(position(&child), (10, 20));
}
