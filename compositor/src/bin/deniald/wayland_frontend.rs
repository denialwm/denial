use std::collections::{BTreeMap, HashMap, HashSet};
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::hash::Hash;
use std::sync::Arc;
use std::time::{Duration, Instant};

use denial_core::topology::{AtlasPlan, OutputId, OutputTransform, TopologySnapshot};
use super::output_topology::ScrollingLayoutAxis;
use smithay::backend::allocator::Buffer as AllocatorBuffer;
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::drm::{DrmDeviceFd, DrmNode};
use smithay::backend::input::InputTime;
use smithay::backend::egl::EGLDevice;
use smithay::backend::renderer::Bind;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::utils::on_commit_buffer_handler;
use smithay::backend::renderer::utils::{
    RendererSurfaceStateUserData, with_renderer_surface_state,
};
use smithay::backend::renderer::{ImportDma, Renderer};
use smithay::backend::session::libseat::LibSeatSession;
use smithay::desktop::{
    LayerSurface as DesktopLayerSurface, PopupKeyboardGrab, PopupKind, PopupManager,
    PopupPointerGrab, PopupUngrabStrategy, Space, Window, WindowSurfaceType,
    find_popup_root_surface, get_popup_toplevel_coords, layer_map_for_output,
};
use smithay::input::dnd::{DnDGrab, DndGrabHandler, GrabType, Source};
use smithay::input::keyboard::xkb;
use smithay::input::keyboard::XkbConfig;
use smithay::input::pointer::{
    CursorImageStatus, CursorImageSurfaceData, Focus, PointerHandle,
};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::{Output, PhysicalProperties, Subpixel};
use smithay::reexports::calloop::{
    EventLoop, Interest, LoopHandle, Mode as PollMode, PostAction, generic::Generic,
};
use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as XdgDecorationMode;
use smithay::reexports::wayland_server::backend::{
    ClientData, ClientId, DisconnectReason, GlobalId, ObjectId, protocol::ProtocolError,
};
use smithay::reexports::wayland_server::protocol::{
    wl_buffer, wl_output, wl_seat, wl_surface::WlSurface,
};
use smithay::reexports::wayland_server::{Client, Display, DisplayHandle, Resource};
use smithay::utils::{
    Logical, Physical, Point, Rectangle, SERIAL_COUNTER, Serial, Size, Transform,
};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    Blocker, BlockerState, BufferAssignment, CompositorClientState, CompositorHandler,
    CompositorState, SurfaceAttributes, add_blocker, add_post_commit_hook, add_pre_commit_hook,
    get_parent, is_sync_subsurface, with_states,
};
use smithay::wayland::compositor::Cacheable;
use smithay::wayland::cursor_shape::CursorShapeManagerState;
use smithay::wayland::compositor::{
    TraversalAction, with_surface_tree_downward, with_surface_tree_upward,
};
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::wayland::dmabuf::{
    DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier,
};
use smithay::wayland::drm_syncobj::{
    DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState, supports_syncobj_eventfd,
};
use smithay::wayland::fractional_scale::{
    FractionalScaleManagerState, with_fractional_scale,
};
use smithay::wayland::output::{OutputHandler, OutputManagerState};
use smithay::wayland::pointer_constraints::{PointerConstraintsHandler, PointerConstraintsState};
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::selection::SelectionHandler;
use smithay::wayland::selection::data_device::{
    DataDeviceHandler, DataDeviceState, WaylandDndGrabHandler, set_data_device_focus,
};
use smithay::wayland::selection::ext_data_control::{
    DataControlHandler as ExtDataControlHandler, DataControlState as ExtDataControlState,
};
use smithay::wayland::selection::primary_selection::{
    PrimarySelectionHandler, PrimarySelectionState, set_primary_focus,
};
use smithay::wayland::selection::wlr_data_control::{
    DataControlHandler as WlrDataControlHandler, DataControlState as WlrDataControlState,
};
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, SurfaceCachedState, ToplevelSurface, XdgShellHandler,
    XdgShellState, XdgToplevelSurfaceData,
};
use smithay::wayland::shell::xdg::decoration::{XdgDecorationHandler, XdgDecorationState};
use smithay::wayland::shell::wlr_layer::{
    KeyboardInteractivity, LAYER_SURFACE_ROLE, Layer as WlrLayer,
    LayerSurface as WlrLayerSurface, LayerSurfaceCachedState, LayerSurfaceData,
    WlrLayerShellHandler, WlrLayerShellState,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::wayland::single_pixel_buffer::SinglePixelBufferState;
use smithay::wayland::socket::ListeningSocketSource;
use smithay::input::tablet::TabletSeatHandler;
use smithay::wayland::tablet_manager::TabletManagerState;
use smithay::wayland::viewporter::ViewporterState;
use smithay::wayland::alpha_modifier::{AlphaModifierState, AlphaModifierSurfaceCachedState};
use smithay::wayland::xdg_activation::XdgActivationState;
use smithay::wayland::xdg_foreign::{XdgForeignHandler, XdgForeignState};
use tracing::{error, info, warn};

use super::PendingWindowEvent;
use super::RuntimeState;
use super::flutter_runtime::{
    BufferDamage, ExternalTextureFrame, FrameVisibility, ShmSnapshotPool,
};
use super::frame_scheduler::FrameTick;
use super::local_windows::{LocalFlutterWindows, LocalWindowError};
use super::native_shortcut::ShortcutManager;
use super::settings::SettingsManager;
use super::status_bar;
#[cfg(feature = "xwayland")]
use super::window_grab::pointer_grab_drives_window;
use super::window_grab::{
    MoveSurfaceGrab, ResizeEdges, ResizeSurfaceGrab, checked_pointer_grab, constrain_dimension,
};
use super::window_layout::{WindowLayout, create_window_layout};
use super::window_placement_store::{
    RestoredWindowPlacement, WindowIdentity, WindowPlacementState, WindowPlacementStore,
    default_state_path,
};
use super::wire::{
    CursorStateDescription, CursorStateKind, InputLayoutSnapshot, SurfaceLayerDescription,
    SurfaceRoleDescription, WindowContentKind, WindowDescription, WindowGeometry,
    WindowOpacityClass, WindowPlacement, WindowPlacementChange, WindowPlacementPhase,
};

#[path = "wayland_frontend/app_scale.rs"]
mod app_scale;
#[path = "wayland_frontend/app_specific.rs"]
mod app_specific;
#[path = "wayland_frontend/attention.rs"]
mod attention;
#[path = "wayland_frontend/client_input.rs"]
mod client_input;
#[path = "wayland_frontend/own_dialogs.rs"]
mod own_dialogs;
#[path = "wayland_frontend/clipboard.rs"]
mod clipboard_io;
#[path = "wayland_frontend/color_management.rs"]
mod color_management;
#[path = "wayland_frontend/cursor_state.rs"]
mod cursor_state;
#[path = "wayland_frontend/focus.rs"]
mod focus;
#[path = "wayland_frontend/foreign_toplevel.rs"]
mod foreign_toplevel;
#[path = "wayland_frontend/frame_timeline.rs"]
mod frame_timeline;
#[path = "wayland_frontend/gamma_control.rs"]
mod gamma_control;
#[path = "wayland_frontend/handlers.rs"]
mod handlers;
#[path = "wayland_frontend/headset_lease.rs"]
mod headset_lease;
#[path = "wayland_frontend/idle_inhibit.rs"]
mod idle_inhibit;
#[path = "wayland_frontend/implicit_fence.rs"]
mod implicit_fence;
#[path = "wayland_frontend/idle_notify.rs"]
mod idle_notify;
#[path = "wayland_frontend/input.rs"]
mod input;
#[path = "wayland_frontend/input_deck.rs"]
mod input_deck;
#[path = "wayland_frontend/input_hotplug.rs"]
mod input_hotplug;
#[path = "wayland_frontend/input_timestamps.rs"]
mod input_timestamps;
pub(super) use input_deck::{snapshot as input_deck_snapshot, synchronize_input_deck};
#[path = "wayland_frontend/input_method.rs"]
pub(super) mod input_method;
#[path = "wayland_frontend/exact_placement.rs"]
mod exact_placement;
#[path = "wayland_frontend/insets.rs"]
mod insets;
#[path = "wayland_frontend/orientation_lock.rs"]
mod orientation_lock;
#[path = "wayland_frontend/managed_window.rs"]
mod managed_window;
pub(super) use focus::{restore_shell_keyboard_focus, suspend_keyboard_focus_for_shell};
pub(super) use input::{dispatch_shell_keyboard, phone_screen_on, reconcile_flutter_pointer_route};
pub(super) use input::eis::command as eis_command;
#[path = "wayland_frontend/ambient.rs"]
mod ambient;
#[path = "wayland_frontend/input_source.rs"]
mod input_source;
#[path = "wayland_frontend/layer_shell.rs"]
mod layer_shell;
#[path = "wayland_frontend/minimized.rs"]
mod minimized;
#[path = "wayland_frontend/rotation_hold.rs"]
mod rotation_hold;
#[path = "wayland_frontend/output_power.rs"]
mod output_power;
#[path = "wayland_frontend/pet.rs"]
mod pet;
#[path = "wayland_frontend/widget.rs"]
mod widget;
pub(super) use widget::apply_commands as apply_widget_commands;
#[path = "wayland_frontend/phone_desk.rs"]
mod phone_desk;
#[path = "wayland_frontend/presentation.rs"]
mod presentation;
#[path = "wayland_frontend/scene_input.rs"]
mod scene_input;
#[path = "wayland_frontend/screencopy.rs"]
mod screencopy;
#[path = "wayland_frontend/security_context.rs"]
mod security_context;
#[path = "wayland_frontend/startup.rs"]
mod startup;
pub(crate) use startup::FrontendConfig;
#[path = "wayland_frontend/subsurface_position.rs"]
mod subsurface_position;
#[path = "wayland_frontend/surface_pipeline.rs"]
mod surface_pipeline;
pub(crate) use screencopy::{
    OutputCompositeSource, compose_output_targets_to_atlas, copy_atlas_region_to_memory,
};
use surface_pipeline::SurfaceTreeRoot;
pub(crate) use surface_pipeline::canvas_rect_to_buffer;
#[path = "wayland_frontend/surface_snapshot.rs"]
mod surface_snapshot;
#[path = "wayland_frontend/text_input.rs"]
mod text_input;
#[path = "wayland_frontend/topology.rs"]
mod topology;
#[path = "wayland_frontend/touch_gestures.rs"]
mod touch_gestures;
#[path = "wayland_frontend/window_layout.rs"]
mod window_layout_adapter;
pub(crate) use window_layout_adapter::LayoutDropTarget;
#[path = "wayland_frontend/mobile_splits.rs"]
mod mobile_splits;
#[path = "wayland_frontend/encrypted_home.rs"]
mod encrypted_home;
#[path = "wayland_frontend/session_apps.rs"]
mod session_apps;
#[path = "wayland_frontend/window_report.rs"]
mod window_report;
pub(crate) use window_report::{SleepHoldReport, WindowsReport};
#[path = "wayland_frontend/shortcuts_inhibit.rs"]
mod shortcuts_inhibit;
#[path = "wayland_frontend/shortcut_recording.rs"]
mod shortcut_recording;
#[path = "wayland_frontend/window_management.rs"]
mod window_management;
#[path = "wayland_frontend/surface_table.rs"]
mod surface_table;
#[path = "wayland_frontend/window_outputs.rs"]
mod window_outputs;
#[path = "wayland_frontend/window_place.rs"]
mod window_place;
#[path = "wayland_frontend/window_presentation.rs"]
mod window_presentation;
#[path = "wayland_frontend/window_rules.rs"]
mod window_rules;
#[path = "wayland_frontend/shell_drop.rs"]
mod shell_drop;
#[path = "wayland_frontend/window_registry.rs"]
mod window_registry;
#[path = "wayland_frontend/window_state.rs"]
mod window_state;
#[path = "wayland_frontend/workspace.rs"]
mod workspace;
#[cfg_attr(
    not(feature = "xwayland"),
    path = "wayland_frontend/xwayland_disabled.rs"
)]
#[cfg_attr(feature = "xwayland", path = "wayland_frontend/xwayland.rs")]
mod xwayland;

pub(super) use clipboard_io::DeferredClipboardCapture;
pub(super) use clipboard_io::{
    apply_clipboard_actions, cancel_clipboard_captures, cancel_primary_copy,
};
use focus::{ClientSurface, KeyboardFocusTarget};
use handlers::{MAX_WAYLAND_CLIENTS, WaylandClientBudget};
use idle_inhibit::IdleInhibitors;
use input::{ClientInputRoute, RoutedPointerTarget};
pub(super) use input::{cancel_darkened_touches, init_libinput, reset_all_input_devices};
pub(super) use input::{
    install_keyboard_settings, install_mouse_settings, install_touchpad_settings,
};
use input_method::EditorEndpoint;
use input_method::InputMethodManager;
use managed_window::toplevel_has_state;
use output_power::OutputPowerManager;
use surface_snapshot::{shm_cache_budget_for_atlas, snapshot_shm_buffer};
use surface_table::{FastRectHit, SurfaceTable};
pub(crate) use text_input::{SoftwareKeyboardState, TextInputEnterAction};
use text_input::{SeatFocusKind, TextInputManager};
pub(crate) use shell_drop::{
    REPLY_CHANNEL as SHELL_DROP_REPLY_CHANNEL, ShellDropReply, synchronize_shell_drops,
};
pub(super) use topology::saturating_point_add;
use topology::{
    centered_transient_geometry, choose_popup_output, clamp_window_geometry, configure_output,
    output_logical_bounds, saturating_point_sub,
};
pub(super) use window_management::ShellFrame;
use window_management::{ShellFrames, shell_content_geometry};
pub(super) use window_management::{
    apply_window_commands, finalize_topology_window_reconciliation, finish_desk_window_drag,
    leave_lock_camera, queue_local_flutter_window_placement, queue_transient_window_placement, queue_window_placement,
    refuse_window_commands, release_window_for_move_drag, rest_window_below_top_edge,
    shell_frame_geometry,
    synchronize_over_lock_window, window_accepts_deferred_move_grab,
};
use window_registry::{WindowId, WindowRegistry};
pub(crate) use window_rules::WindowRule;

const MAX_PENDING_DMABUF_IMPORTS: usize = 128;
const XDG_ACTIVATION_TOKEN_LIFETIME: Duration = Duration::from_secs(10);
/// On a phone there is no taskbar to flash when an already-open app asks for
/// attention. An activation request arriving right after a user press on the
/// phone still brings that window to the front.
const MOBILE_ACTIVATION_GRACE: Duration = Duration::from_secs(3);
/// How often a window or layer surface the composer hides gets its frame
/// callbacks: once a second, a little early so a client timing them lands
/// within it.
const HIDDEN_FRAME_INTERVAL: Duration = Duration::from_millis(995);

fn dmabuf_import_queue_has_capacity(pending: usize) -> bool {
    pending < MAX_PENDING_DMABUF_IMPORTS
}

#[derive(Debug)]
struct OutputWindowMembership<K, V> {
    output_by_window: HashMap<K, OutputId>,
    windows_by_output: HashMap<OutputId, Vec<(K, V)>>,
    windows_by_root: HashMap<K, V>,
    touch_device_outputs: std::cell::RefCell<HashMap<String, Option<(usize, OutputId)>>>,
    generation: u64,
}

impl<K, V> Default for OutputWindowMembership<K, V> {
    fn default() -> Self {
        Self {
            output_by_window: HashMap::new(),
            windows_by_output: HashMap::new(),
            windows_by_root: HashMap::new(),
            touch_device_outputs: std::cell::RefCell::new(HashMap::new()),
            generation: 0,
        }
    }
}

impl<K: Clone + Eq + Hash, V> OutputWindowMembership<K, V> {
    fn generation(&self) -> u64 {
        self.generation
    }

    fn window_by_key(&self, key: &K) -> Option<&V> {
        self.windows_by_root.get(key)
    }

    fn touch_device_outputs(
        &self,
    ) -> &std::cell::RefCell<HashMap<String, Option<(usize, OutputId)>>> {
        &self.touch_device_outputs
    }

    fn remove_touch_device(&self, sysname: &str) {
        self.touch_device_outputs.borrow_mut().remove(sysname);
    }

    fn remove_output_entry(&mut self, key: &K) -> Option<V> {
        let output = self.output_by_window.remove(key)?;
        let windows = self
            .windows_by_output
            .get_mut(&output)
            .expect("window output index lost its output bucket");
        let index = windows
            .iter()
            .position(|(candidate, _)| candidate == key)
            .expect("window output index lost its window entry");
        let (_, value) = windows.swap_remove(index);
        if windows.is_empty() {
            self.windows_by_output.remove(&output);
        }
        self.generation = self.generation.wrapping_add(1);
        Some(value)
    }

    fn update(&mut self, key: K, value: V, output: Option<OutputId>) -> bool
    where
        V: Clone,
    {
        self.windows_by_root.insert(key.clone(), value.clone());
        if self.output_by_window.get(&key).copied() == output {
            return false;
        }
        self.remove_output_entry(&key);
        let Some(output) = output else {
            return true;
        };
        self.output_by_window.insert(key.clone(), output);
        self.windows_by_output
            .entry(output)
            .or_default()
            .push((key, value));
        self.generation = self.generation.wrapping_add(1);
        true
    }

    fn remove(&mut self, key: &K) -> Option<V> {
        let removed_root = self.windows_by_root.remove(key);
        let removed_output = self.remove_output_entry(key);
        removed_root.or(removed_output)
    }

    fn clear(&mut self) {
        self.output_by_window.clear();
        self.windows_by_output.clear();
        self.windows_by_root.clear();
        self.touch_device_outputs.borrow_mut().clear();
        self.generation = self.generation.wrapping_add(1);
    }

    fn windows(&self, output: OutputId) -> impl Iterator<Item = &V> {
        self.windows_by_output
            .get(&output)
            .into_iter()
            .flatten()
            .map(|(_, window)| window)
    }
}

#[derive(Debug, Default)]
struct ParkedWallpaperRoots {
    roots: HashSet<ObjectId>,
    generation: u64,
}

impl ParkedWallpaperRoots {
    fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    fn contains(&self, id: &ObjectId) -> bool {
        self.roots.contains(id)
    }

    fn insert(&mut self, id: ObjectId) -> bool {
        let inserted = self.roots.insert(id);
        if inserted {
            self.generation = self.generation.wrapping_add(1);
        }
        inserted
    }

    fn remove(&mut self, id: &ObjectId) -> bool {
        let removed = self.roots.remove(id);
        if removed {
            self.generation = self.generation.wrapping_add(1);
        }
        removed
    }

    fn take(&mut self) -> HashSet<ObjectId> {
        if !self.roots.is_empty() {
            self.generation = self.generation.wrapping_add(1);
        }
        std::mem::take(&mut self.roots)
    }

    fn generation(&self) -> u64 {
        self.generation
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CursorPublication {
    Hidden,
    Named(&'static str),
    Surface(WlSurface),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClientCursorIntent {
    Hidden,
    Named(&'static str),
    Surface,
}

fn resolved_client_cursor_intent(
    intent: ClientCursorIntent,
    allow_surface: bool,
    shell_cursor_override: bool,
) -> ClientCursorIntent {
    if shell_cursor_override {
        return ClientCursorIntent::Named("default");
    }
    match intent {
        ClientCursorIntent::Surface if !allow_surface => ClientCursorIntent::Named("default"),
        intent => intent,
    }
}

fn cursor_hotspot_after_buffer_delta(
    mut hotspot: Point<i32, Logical>,
    buffer_delta: Point<i32, Logical>,
) -> Point<i32, Logical> {
    hotspot -= buffer_delta;
    hotspot
}

fn cursor_frame_callback_matches(cursor_output: Option<OutputId>, tick_output: OutputId) -> bool {
    cursor_output.is_none_or(|output| output == tick_output)
}

fn accepted_flutter_cursor_shape(
    target: RoutedPointerTarget,
    shape: &'static str,
) -> Option<&'static str> {
    matches!(target, RoutedPointerTarget::Flutter).then_some(shape)
}

fn cursor_position_for_modality(pointer_visible: bool, position: (f64, f64)) -> Option<(f64, f64)> {
    pointer_visible.then_some(position)
}

#[path = "wayland_frontend/output_metadata.rs"]
mod output_metadata;

pub(super) struct WaylandFrontend {
    output_metadata_device: DrmDeviceFd,
    socket_name: OsString,
    client_budget: Arc<WaylandClientBudget>,
    loop_handle: LoopHandle<'static, RuntimeState>,
    pub display_handle: DisplayHandle,
    pub space: Space<Window>,
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub xdg_foreign_state: XdgForeignState,
    pub xdg_activation_state: XdgActivationState,
    /// Windows that ask for the user; see `attention`.
    attention: Vec<Window>,
    pub(crate) xwayland: xwayland::XWaylandState,
    pub _relative_pointer_manager_state: RelativePointerManagerState,
    pub _pointer_constraints_state: PointerConstraintsState,
    _viewporter_state: ViewporterState,
    _single_pixel_buffer_state: SinglePixelBufferState,
    _alpha_modifier_state: AlphaModifierState,
    _fractional_scale_manager_state: FractionalScaleManagerState,
    _xdg_decoration_state: XdgDecorationState,
    _cursor_shape_state: CursorShapeManagerState,
    _tablet_manager_state: TabletManagerState,
    pub shm_state: ShmState,
    pub dmabuf_state: DmabufState,
    drm_syncobj_state: Option<DrmSyncobjState>,
    headset_leases: headset_lease::HeadsetLeases,
    dmabuf_global: Option<DmabufGlobal>,
    dmabuf_render_node: Option<DrmNode>,
    pending_dmabuf_imports: Vec<(Dmabuf, ImportNotifier)>,
    dmabuf_import_queue_saturated: bool,
    /// A client destroyed a buffer since the renderer's dma-buf cache was
    /// last pruned: its test import holds the buffer's memory until then.
    destroyed_buffers_unpruned: bool,
    /// A client destroyed a dma-buf since the Flutter renderer last dropped
    /// bindings of gone dma-bufs.
    dmabuf_bindings_dirty: bool,
    /// Unified per-surface metadata table (buffer presence, SHM snapshots,
    /// pending commits, revisions, damage commits, stable IDs, input root IDs,
    /// hidden frame throttling, and flat hit-test cache).
    surfaces: SurfaceTable,
    shm_snapshot_pool: Arc<ShmSnapshotPool>,
    shm_snapshot_bytes: usize,
    shm_snapshot_budget_bytes: usize,
    next_shm_revision: u64,
    /// Surfaces whose SHM snapshot is out of date under an opaque child.
    covered_shm_surfaces: Vec<WlSurface>,
    committed_surfaces_scratch: Vec<WlSurface>,
    published_surface_ids_scratch: Vec<u64>,
    scene_windows_scratch: Vec<WindowDescription>,
    scene_textures_scratch: Vec<ExternalTextureFrame>,
    scene_popups_scratch: Vec<(PopupKind, Point<i32, Logical>)>,
    scene_surface_windows: HashMap<u64, u64>,
    scene_surface_windows_scratch: HashMap<u64, u64>,
    scene_layer_surface_roots: HashSet<u64>,
    scene_layer_surface_roots_scratch: HashSet<u64>,
    scene_surface_widgets: HashSet<u64>,
    scene_surface_widgets_scratch: HashSet<u64>,
    scene_elements_scratch: Vec<Window>,
    scene_previous_index_scratch: HashMap<u64, usize>,
    window_membership_scratch: Vec<Window>,
    output_window_membership: OutputWindowMembership<ObjectId, Window>,
    pending_frame_callback_windows: HashSet<ObjectId>,
    /// Each output's next tick: when a client buffer must be ready to be
    /// taken into that output's next frame, and the period after it.
    next_output_ticks: Vec<(OutputId, Instant, Duration)>,
    minimized_windows: minimized::MinimizedWindows,
    pending_layer_frame_callback_roots: HashSet<ObjectId>,
    /// Wallpapers (background layer surfaces) that asked for a frame while
    /// no output showed them, by root surface. They get it once one does:
    /// a wallpaper under an app or behind a dark screen draws nothing.
    parked_wallpaper_frame_roots: ParkedWallpaperRoots,
    parked_wallpaper_shown_cache: std::cell::Cell<Option<((u64, u64, u64, u64), bool)>>,
    pending_input_method_frame_callbacks: HashSet<ObjectId>,
    pending_widget_frame_callback_roots: HashSet<ObjectId>,
    local_windows: LocalFlutterWindows,
    next_buffer_revision: u64,
    surfaces_by_id: HashMap<u64, WlSurface>,
    next_surface_id: u64,
    window_registry: WindowRegistry,
    window_layout: Box<dyn WindowLayout<ObjectId>>,
    workspace_drop_preview: Option<window_management::WorkspaceDropPreview>,
    input_layout: Option<InputLayoutSnapshot>,
    shell_keyboard_focus: Option<KeyboardFocusTarget>,
    input_visibility_known: bool,
    sampled_surface_ids: HashSet<u64>,
    client_input_route_cache: Option<ClientInputRoute>,
    client_pointer_capture: Option<ClientInputRoute>,
    pointer_constraint_escape: input::PointerConstraintEscape,
    client_pointer_buttons: HashSet<u32>,
    retired_pointer_buttons: HashSet<u32>,
    client_pointer_presses: Vec<input::ClientPointerPress>,
    /// The newest explicit XDG popup grab installed on the seat.
    client_popup_grab: Option<smithay::desktop::PopupGrab<RuntimeState>>,
    flutter_pointer_press: Option<FlutterPointerPress>,
    /// A move or resize the shell started from its own chrome holds the
    /// pointer. Flutter still owns the press it began with, and is told when
    /// it ends.
    shell_window_grab_active: bool,
    /// The latest contact the shell holds: what a move or resize started from
    /// the shell's chrome by touch takes over.
    flutter_touch_press: Option<FlutterTouchPress>,
    /// The contact that drives a move or resize the shell or a client started.
    /// Its motion moves the pointer grab and its lift releases it; whoever
    /// held the contact saw it cancelled when the grab began.
    shell_touch_grab_slot: Option<i32>,
    /// The frames the shell draws around decorated windows.
    shell_frames: ShellFrames,
    /// The frames the shell draws on single outputs, by monitor id, where
    /// they differ from `shell_frames`: its own scale differs by screen.
    output_shell_frames: std::collections::HashMap<i64, ShellFrames>,
    /// Whether the running shell declared `shell_frames` itself. A frame
    /// belongs to the shell that draws it and does not outlive it.
    shell_frames_declared: bool,
    clipboard_drag_active: bool,
    client_drag_active: bool,
    shell_drops: shell_drop::ShellDrops,
    drag_icon: Option<WlSurface>,
    drag_icon_offset: Point<i32, Logical>,
    pending_drag_icon: bool,
    pending_drag_frame_callback_roots: HashSet<ObjectId>,
    compositor_pointer_grab_active: bool,
    wayland_pointer_buttons: HashSet<u32>,
    routed_pointer_target: RoutedPointerTarget,
    /// Whether the most recent pointing modality is a physical pointer.
    ///
    /// Layout reconciliation may route Smithay's stored pointer location even
    /// when no mouse or touchpad has produced input.  Keep that protocol state
    /// independent from cursor visibility so opening a client cannot invent a
    /// cursor on a touch-only system.
    pointer_cursor_visible: bool,
    /// Last-writer-wins handoff from the routed pointer owner's cursor request
    /// to the Flutter-owned software cursor.
    pending_cursor_state: Option<CursorPublication>,
    published_cursor_state: Option<CursorPublication>,
    pending_cursor_metadata: bool,
    pending_cursor_buffer_surface_ids: HashSet<u64>,
    cursor_state_layers_scratch: Vec<SurfaceLayerDescription>,
    cursor_state_textures_scratch: Vec<ExternalTextureFrame>,
    pending_cursor_frame_callback_roots: HashSet<ObjectId>,
    cursor_output: Option<OutputId>,
    cursor_output_scale: Option<f64>,
    /// Latest compositor-authoritative pointer position for cursor painting
    /// while Flutter pointer hit testing is intentionally inactive.
    ///
    /// This bypasses Flutter hit testing while a Wayland client owns input.
    pending_cursor_position: Option<(f64, f64)>,
    /// Scene-space pointer or contact position queued by an active floating
    /// window move grab so the shell can evaluate per-monitor snap zones.
    pending_drag_position: Option<(f64, f64)>,
    flutter_touch_slots: HashSet<i32>,
    /// Touch slots delivered to a shared widget surface while simultaneously
    /// observed by Flutter's gesture arena (`slot -> widget_id`).
    flutter_observed_touch_slots: HashMap<i32, u64>,
    client_touch_routes: HashMap<i32, ClientInputRoute>,
    /// Where each finger on a client went down. An entry counts only while its
    /// slot has a route in `client_touch_routes`.
    client_touch_presses: HashMap<i32, ClientTouchPress>,
    /// Client contacts that started in a shell edge-swipe region and may
    /// still be claimed by Flutter.
    edge_swipe_candidates: HashMap<i32, input::edge_swipe::EdgeSwipeCandidate>,
    client_touch_frame_pending: bool,
    touch_gestures: touch_gestures::TouchGestureState,
    flutter_keyboard_keys: HashSet<u32>,
    shell_keyboard_keys: HashSet<u32>,
    flutter_compose: Option<xkb::compose::State>,
    flutter_repeat_key: Option<u32>,
    /// The window the cursor last entered, for `layout.focusFollowsCursor`.
    cursor_entered_window: Option<u64>,
    /// The emulated-input connections, oldest first.
    eis_connections: Vec<input::eis::EisConnection>,
    virtual_pointers: input::virtual_pointer::VirtualPointers,
    virtual_keyboards: input::virtual_keyboard::VirtualKeyboards,
    flutter_repeat_generation: u64,
    flutter_repeat_token: Option<RegistrationToken>,
    retired_keyboard_keys: HashSet<u32>,
    workspaces_enabled: bool,
    workspace_count: u8,
    active_workspaces: HashMap<OutputId, u8>,
    window_placements: WindowPlacementStore,
    window_rules: Vec<window_rules::WindowRule>,
    pub _output_manager_state: OutputManagerState,
    pub seat_state: SeatState<RuntimeState>,
    pub data_device_state: DataDeviceState,
    pub primary_selection_state: PrimarySelectionState,
    primary_selection: clipboard_io::PrimarySelectionTracker,
    ext_data_control_state: ExtDataControlState,
    wlr_data_control_state: WlrDataControlState,
    pub popups: PopupManager,
    pub seat: Seat<RuntimeState>,
    session: LibSeatSession,
    layer_shell_state: WlrLayerShellState,
    libinput: smithay::reexports::input::Libinput,
    input_rescan: input_hotplug::InputRescan,
    pub(super) settings: SettingsManager,
    pub(super) shortcuts: ShortcutManager,
    pub(super) keyboard_layout_names: Vec<String>,
    pub(super) active_keyboard_layout: usize,
    pub(super) keyboard_configuration_changed: bool,
    presentation: presentation::PresentationTracker,
    frame_timeline: frame_timeline::FrameTimelineManager,
    pets: pet::Pets,
    widgets: widget::Widgets,
    ambient: ambient::AmbientSurfaces,
    mobile_shell: bool,
    mobile_splits: mobile_splits::MobileSplitState,
    /// Connected built-in panels the display policy keeps dark: covered by
    /// the lid or a monitor, or left off by `disabled=`.
    dark_panels: Vec<String>,
    /// The output under the last touch down or button press.
    last_press_output: Option<OutputId>,
    /// When the user last pressed on the phone's screen (or a key while the
    /// phone had focus), for mobile activation grace.
    last_phone_press_at: Option<std::time::Instant>,
    recent_presses: client_input::RecentPresses,
    idle_inhibitors: IdleInhibitors,
    idle_inhibition_dirty: bool,
    /// Windows were shown, hidden, opened or closed since bypass charging
    /// last looked at which apps are on screen.
    charge_hold_dirty: bool,
    idle_inhibition_cached: bool,
    /// What idle clients were last told.
    idle_notified: bool,
    /// An app holds idling off through the ScreenSaver or Inhibit portal
    /// interfaces, which name no window.
    portal_idle_inhibit: bool,
    /// The user holds idling off with the "stay awake" quick tile.
    stay_awake: bool,
    idle_notifier: smithay::wayland::idle_notify::IdleNotifierState<RuntimeState>,
    output_power: OutputPowerManager,
    shortcuts_inhibit: shortcuts_inhibit::ShortcutsInhibit,
    shortcut_recording: shortcut_recording::ShortcutRecording,
    input_timestamps: input_timestamps::InputTimestamps,
    gamma_control: gamma_control::GammaControlManager,
    color_management: color_management::ColorManagement,
    screencopy: screencopy::ScreencopyManager,
    foreign_toplevel_management: foreign_toplevel::ForeignToplevelManagement,
    security_context: security_context::SecurityContextManager,
    text_input: TextInputManager,
    keyboard_insets: insets::KeyboardInsets,
    system_insets: insets::SystemInsets,
    orientation_locks: orientation_lock::OrientationLocks,
    input_method: InputMethodManager,
    outputs: Vec<WaylandOutput>,
    scrolling_layout_axes: BTreeMap<String, ScrollingLayoutAxis>,
    work_area: crate::options::WorkAreaOptions,
    ticker_output: Option<OutputId>,
    next_window_offset: i32,
    desktop_bounds: smithay::utils::Rectangle<i32, Logical>,
    input_deck_output: Option<OutputId>,
    touch_bounds: smithay::utils::Rectangle<i32, Logical>,
    touch_transform: OutputTransform,
    tablet_output_mappings: HashMap<String, String>,
    pointer_location: Point<f64, Logical>,
    /// The pointer's focus got relative motion in the frame being sent.
    pointer_frame_has_relative: bool,
    cursor_status: CursorImageStatus,
    /// The pen's cursor, while the pen has the cursor.
    pen_cursor: Option<cursor_state::PenCursor>,
    atlas_origin: Point<f64, Logical>,
    atlas_scale: f64,
}

#[derive(Clone, Copy, Debug)]
struct FlutterPointerPress {
    button: u32,
    serial: Serial,
    time: InputTime,
    location: Point<f64, Logical>,
}

/// The latest contact the shell took, where it went down.
#[derive(Clone, Copy, Debug)]
struct FlutterTouchPress {
    slot: i32,
    time: InputTime,
    location: Point<f64, Logical>,
}

/// A finger a client was given, where it went down.
#[derive(Clone, Copy, Debug)]
struct ClientTouchPress {
    slot: i32,
    serial: Serial,
    time: InputTime,
    location: Point<f64, Logical>,
}

struct WaylandOutput {
    id: OutputId,
    connector: String,
    transform: OutputTransform,
    output: Output,
    global: GlobalId,
    logical_geometry: Rectangle<i32, Logical>,
    /// The mobile status bar's height here, in the output's logical pixels.
    status_inset: i32,
    capture_source: Rectangle<i32, Physical>,
    capture_size: Size<i32, Physical>,
    powered: bool,
    client_powered: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InitialXdgPlacementPolicy {
    SkipSaved,
    ClientSized,
    RestoreShellState,
}

fn initial_xdg_placement_policy(
    has_parent: bool,
    has_same_app_sibling: bool,
    initial_configure_sent: bool,
    client_state_request_seen: bool,
    client_state: WindowPlacementState,
    saved_state: WindowPlacementState,
) -> InitialXdgPlacementPolicy {
    if has_parent
        || has_same_app_sibling
        || initial_configure_sent
        || client_state.maximized
        || client_state.fullscreen
    {
        return InitialXdgPlacementPolicy::SkipSaved;
    }
    if !client_state_request_seen && (saved_state.maximized || saved_state.fullscreen) {
        InitialXdgPlacementPolicy::RestoreShellState
    } else {
        InitialXdgPlacementPolicy::ClientSized
    }
}

#[derive(Clone, Copy)]
struct PendingClientSizedPlacement {
    requested_location: Point<i32, Logical>,
    output_id: OutputId,
    /// Where a window rule or PiP default puts it instead, from -1 to 1 across the work area.
    position: Option<(f64, f64)>,
    /// Logical inset inside the work area when aligning with `position`.
    margin: i32,
}

#[derive(Clone, Copy)]
struct PendingAuxiliaryToplevelPlacement {
    pointer_location: Point<i32, Logical>,
    output_id: OutputId,
}

const fn should_place_auxiliary_toplevel_at_pointer(
    has_parent: bool,
    has_same_app_sibling: bool,
    layout_managed: bool,
) -> bool {
    !has_parent && has_same_app_sibling && !layout_managed
}

#[cfg(test)]
mod initial_toplevel_placement_tests {
    use super::*;

    #[test]
    fn only_unparented_floating_siblings_follow_the_pointer() {
        assert!(should_place_auxiliary_toplevel_at_pointer(
            false, true, false
        ));
        assert!(!should_place_auxiliary_toplevel_at_pointer(
            true, true, false
        ));
        assert!(!should_place_auxiliary_toplevel_at_pointer(
            false, false, false
        ));
        assert!(!should_place_auxiliary_toplevel_at_pointer(
            false, true, true
        ));
    }
}

/// The single compositor-side geometry contract for a managed window.
///
/// Protocol callbacks may acknowledge or challenge this target, but neither
/// XDG nor Xwayland gets a second placement record. Pending targets disappear
/// after acknowledgement; authoritative targets remain until the policy which
/// owns them (layout, client state, or shell state) explicitly replaces them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WindowGeometryIntent {
    target: Rectangle<i32, Logical>,
    authority: WindowGeometryAuthority,
    reassertion: WindowGeometryReassertion,
}

impl WindowGeometryIntent {
    fn for_contract(
        target: Rectangle<i32, Logical>,
        authority: WindowGeometryAuthority,
        previous: Option<Self>,
    ) -> Self {
        let reassertion = previous
            .filter(|previous| previous.target == target && previous.authority == authority)
            .map_or(WindowGeometryReassertion::Available, |previous| {
                previous.reassertion
            });
        Self {
            target,
            authority,
            reassertion,
        }
    }

    fn retained_after_commit(self, committed: Size<i32, Logical>) -> bool {
        committed != self.target.size || self.authority.persistent()
    }

    fn claim_reassertion(&mut self) -> WindowGeometryReassertionAction {
        match self.reassertion {
            WindowGeometryReassertion::Available => {
                self.reassertion = WindowGeometryReassertion::Sent;
                WindowGeometryReassertionAction::Send
            }
            WindowGeometryReassertion::Sent => {
                self.reassertion = WindowGeometryReassertion::Suppressed;
                WindowGeometryReassertionAction::ReportSuppressed
            }
            WindowGeometryReassertion::Suppressed => WindowGeometryReassertionAction::Suppress,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum WindowGeometryReassertion {
    #[default]
    Available,
    Sent,
    Suppressed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WindowGeometryReassertionAction {
    Send,
    ReportSuppressed,
    Suppress,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WindowGeometryAuthority {
    Pending,
    Layout,
    ClientState,
    Shell,
    Exact,
}

impl WindowGeometryAuthority {
    const fn persistent(self) -> bool {
        !matches!(self, Self::Pending)
    }

    const fn exact(self) -> bool {
        matches!(self, Self::Shell | Self::Exact)
    }
}

fn committed_size_requires_reassertion(
    target: Size<i32, Logical>,
    preview: Option<Size<i32, Logical>>,
    committed: Size<i32, Logical>,
) -> bool {
    // Initial and unmapped surface trees have no usable content geometry.
    // In particular, a client building its subsurface tree may commit several
    // times before its first non-empty window. Those commits do not reject a
    // configure and must not spend the contract's single resize reassertion.
    committed.w > 0 && committed.h > 0 && preview.is_none() && committed != target
}

#[cfg(test)]
mod window_geometry_intent_tests {
    use super::*;

    fn intent(authority: WindowGeometryAuthority) -> WindowGeometryIntent {
        WindowGeometryIntent {
            target: Rectangle::new((10, 20).into(), (800, 600).into()),
            authority,
            reassertion: WindowGeometryReassertion::Available,
        }
    }

    #[test]
    fn matching_commit_releases_only_one_shot_geometry() {
        let committed = Size::from((800, 600));
        assert!(!intent(WindowGeometryAuthority::Pending).retained_after_commit(committed));
        assert!(intent(WindowGeometryAuthority::Layout).retained_after_commit(committed));
        assert!(intent(WindowGeometryAuthority::ClientState).retained_after_commit(committed));
        assert!(intent(WindowGeometryAuthority::Shell).retained_after_commit(committed));
        assert!(intent(WindowGeometryAuthority::Exact).retained_after_commit(committed));
    }

    #[test]
    fn mismatched_commit_never_replaces_the_current_target() {
        let committed = Size::from((1920, 1080));
        for authority in [
            WindowGeometryAuthority::Pending,
            WindowGeometryAuthority::Layout,
            WindowGeometryAuthority::ClientState,
            WindowGeometryAuthority::Shell,
            WindowGeometryAuthority::Exact,
        ] {
            assert!(intent(authority).retained_after_commit(committed));
        }
    }

    #[test]
    fn layout_preview_suppresses_authoritative_size_reassertion() {
        let target = Size::from((800, 600));
        let preview = Size::from((400, 600));

        assert!(!committed_size_requires_reassertion(
            target,
            Some(preview),
            preview,
        ));
        assert!(!committed_size_requires_reassertion(
            target,
            Some(preview),
            Size::from((640, 600)),
        ));
        assert!(committed_size_requires_reassertion(target, None, preview,));
    }

    #[test]
    fn empty_startup_commits_preserve_the_first_real_resize_retry() {
        let mut intent = intent(WindowGeometryAuthority::Layout);
        for committed in [(0, 0), (0, 600), (800, 0), (0, 0)] {
            let committed = Size::from(committed);
            if committed_size_requires_reassertion(intent.target.size, None, committed) {
                intent.claim_reassertion();
            }
            assert_eq!(intent.reassertion, WindowGeometryReassertion::Available);
            assert!(intent.retained_after_commit(committed));
        }

        let first_content = Size::from((1024, 768));
        assert!(committed_size_requires_reassertion(
            intent.target.size,
            None,
            first_content,
        ));
        assert_eq!(
            intent.claim_reassertion(),
            WindowGeometryReassertionAction::Send
        );
        // A real mismatch still gets only one retry, even if an empty commit
        // follows it. Preserve the configure-loop protection for live clients.
        assert!(!committed_size_requires_reassertion(
            intent.target.size,
            None,
            Size::from((0, 0)),
        ));
        assert_eq!(
            intent.claim_reassertion(),
            WindowGeometryReassertionAction::ReportSuppressed
        );
    }

    #[test]
    fn matching_first_content_does_not_reassert_geometry() {
        let intent = intent(WindowGeometryAuthority::Pending);
        assert!(!committed_size_requires_reassertion(
            intent.target.size,
            None,
            intent.target.size,
        ));
        assert!(!intent.retained_after_commit(intent.target.size));
    }

    #[test]
    fn one_geometry_contract_can_only_reassert_once() {
        let mut intent = intent(WindowGeometryAuthority::Layout);
        assert_eq!(
            intent.claim_reassertion(),
            WindowGeometryReassertionAction::Send
        );
        assert_eq!(
            intent.claim_reassertion(),
            WindowGeometryReassertionAction::ReportSuppressed
        );
        assert_eq!(
            intent.claim_reassertion(),
            WindowGeometryReassertionAction::Suppress
        );
    }

    #[test]
    fn unchanged_geometry_contract_preserves_its_reassertion_guard() {
        let target = Rectangle::new((10, 20).into(), (800, 600).into());
        let mut previous =
            WindowGeometryIntent::for_contract(target, WindowGeometryAuthority::Layout, None);
        assert_eq!(
            previous.claim_reassertion(),
            WindowGeometryReassertionAction::Send
        );

        let unchanged = WindowGeometryIntent::for_contract(
            target,
            WindowGeometryAuthority::Layout,
            Some(previous),
        );
        assert_eq!(unchanged.reassertion, WindowGeometryReassertion::Sent);

        let changed = WindowGeometryIntent::for_contract(
            Rectangle::new((10, 20).into(), (900, 600).into()),
            WindowGeometryAuthority::Layout,
            Some(previous),
        );
        assert_eq!(changed.reassertion, WindowGeometryReassertion::Available);
    }
}

#[derive(Clone, Copy)]
struct SurfaceTreeContext {
    location: Point<i32, Logical>,
    /// The parent's unrounded rectangle; differs from `location` and its
    /// viewport size only under an exact placement.
    exact: (Point<f64, Logical>, Size<f64, Logical>),
    parent_surface_id: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SurfaceCommitKind {
    BufferOnly,
    Metadata,
}

const BORDER_ALPHA_MAX_INSET: i32 = 16;
const BORDER_ALPHA_MIN_COVERAGE_PERCENT: i64 = 90;

fn classify_window_opacity(
    surface_bounds: Rectangle<i32, Logical>,
    content: Rectangle<i32, Logical>,
    opaque_regions: Option<&[Rectangle<i32, Logical>]>,
    opacity: f32,
) -> WindowOpacityClass {
    if opacity < 1.0 || content.size.w <= 0 || content.size.h <= 0 {
        return WindowOpacityClass::ContentTranslucent;
    }
    if !surface_bounds.contains_rect(content) {
        return WindowOpacityClass::ContentTranslucent;
    }
    let Some(opaque_regions) = opaque_regions else {
        return WindowOpacityClass::ContentTranslucent;
    };

    let missing = content.subtract_rects(opaque_regions.iter().copied());
    if missing.is_empty() {
        return WindowOpacityClass::FullyOpaque;
    }

    let content_area = i64::from(content.size.w) * i64::from(content.size.h);
    let missing_area = missing
        .iter()
        .map(|rect| i64::from(rect.size.w) * i64::from(rect.size.h))
        .sum::<i64>();
    let opaque_area = content_area.saturating_sub(missing_area);
    if opaque_area.saturating_mul(100)
        < content_area.saturating_mul(BORDER_ALPHA_MIN_COVERAGE_PERCENT)
    {
        return WindowOpacityClass::ContentTranslucent;
    }

    // XDG window geometry already removes client-side shadow padding. Permit
    // only a narrow residual edge band for rounded corners and decoration
    // antialiasing; any unknown alpha reaching the interior remains genuinely
    // content-translucent.
    let inset = (content.size.w.min(content.size.h) / 10).clamp(1, BORDER_ALPHA_MAX_INSET);
    let interior_size = (content.size.w - inset * 2, content.size.h - inset * 2);
    if interior_size.0 <= 0 || interior_size.1 <= 0 {
        return WindowOpacityClass::ContentTranslucent;
    }
    let interior = Rectangle::new(
        (content.loc.x + inset, content.loc.y + inset).into(),
        interior_size.into(),
    );
    if interior
        .subtract_rects(opaque_regions.iter().copied())
        .is_empty()
    {
        WindowOpacityClass::BorderAlphaOnly
    } else {
        WindowOpacityClass::ContentTranslucent
    }
}

impl SurfaceCommitKind {
    const fn merge(self, next: Self) -> Self {
        if matches!(self, Self::Metadata) || matches!(next, Self::Metadata) {
            Self::Metadata
        } else {
            Self::BufferOnly
        }
    }
}

struct PublishedSurfaceCommits {
    metadata_changed: bool,
    buffer_surface_ids: Vec<u64>,
}

fn input_routing_changed(
    current: Option<&InputLayoutSnapshot>,
    next: &InputLayoutSnapshot,
) -> bool {
    current.is_none_or(|current| {
        current.flags != next.flags
            || current.shell_regions != next.shell_regions
            || current.software_keyboard_regions != next.software_keyboard_regions
            || current.edge_swipe_regions != next.edge_swipe_regions
            || current.windows != next.windows
    })
}

fn input_visibility_changed(
    current: Option<&InputLayoutSnapshot>,
    next: &InputLayoutSnapshot,
) -> bool {
    current.is_none_or(|current| current.visible_surface_ids != next.visible_surface_ids)
}

fn flutter_compose_state() -> Option<xkb::compose::State> {
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| OsString::from("C.UTF-8"));
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    match xkb::compose::Table::new_from_locale(&context, &locale, xkb::compose::COMPILE_NO_FLAGS) {
        Ok(table) => Some(xkb::compose::State::new(
            &table,
            xkb::compose::STATE_NO_FLAGS,
        )),
        Err(()) => {
            warn!(
                ?locale,
                "XKB Compose table is unavailable for Flutter input"
            );
            None
        }
    }
}

impl WaylandFrontend {
    fn accept_wayland_client(
        &mut self,
        client_stream: std::os::unix::net::UnixStream,
        security_context: Option<security_context::SecurityContext>,
    ) {
        let Some(mut client_state) = self.client_budget.try_reserve_client() else {
            warn!(
                limit = MAX_WAYLAND_CLIENTS,
                "discarding Wayland connection because the client budget is exhausted"
            );
            return;
        };
        if let Some(credentials) = socket_peer_credentials(&client_stream) {
            client_state.peer_pid = Some(credentials.pid);
            client_state.peer_uid = Some(credentials.uid);
        }
        client_state.chromium_browser = app_specific::is_chromium_browser(client_state.peer_pid);
        client_state.gecko_browser = app_specific::is_gecko_browser(client_state.peer_pid);
        client_state.own_dialog =
            security_context.is_none() && own_dialogs::is_dialog_program(client_state.peer_pid);
        client_state.security_context = security_context;
        client_state.set_apps_scale(app_scale::connection_scale(
            client_state.peer_pid,
            self.settings.apps_scale(),
        ));
        if let Err(error) = self
            .display_handle
            .insert_client(client_stream, Arc::new(client_state))
        {
            // Resource exhaustion or a client disconnect during accept
            // must not turn a failed connection into a compositor panic.
            // Dropping the stream rejects this client only.
            warn!(%error, "failed to insert Wayland client");
        }
    }
}

fn init_listener(
    display: Display<RuntimeState>,
    event_loop: &mut EventLoop<'_, RuntimeState>,
) -> Result<OsString, Box<dyn Error>> {
    let listening_socket = ListeningSocketSource::new_auto()?;
    let socket_name = listening_socket.socket_name().to_os_string();
    event_loop
        .handle()
        .insert_source(listening_socket, move |client_stream, _, state| {
            info!("accepted Wayland client connection");
            let Some(frontend) = state.wayland.as_mut() else {
                warn!("discarding Wayland connection without frontend state");
                return;
            };
            frontend.accept_wayland_client(client_stream, None);
        })?;
    event_loop.handle().insert_source(
        Generic::new(display, Interest::READ, PollMode::Level),
        |_, display, state| {
            // SAFETY: calloop owns the Display source for the entire event-loop
            // registration and it is removed only when the loop is dropped.
            unsafe {
                let display = display.get_mut();
                display.dispatch_clients(state)?;
                if let Some(frontend) = state.wayland.as_mut() {
                    frontend.finish_color_information();
                    frontend.sync_foreign_toplevel_management();
                }
                display.flush_clients()?;
            }
            Ok(PostAction::Continue)
        },
    )?;
    Ok(socket_name)
}

fn transform_to_wire(transform: Transform) -> u32 {
    match transform {
        Transform::Normal => 0,
        Transform::_90 => 1,
        Transform::_180 => 2,
        Transform::_270 => 3,
        Transform::Flipped => 4,
        Transform::Flipped90 => 5,
        Transform::Flipped180 => 6,
        Transform::Flipped270 => 7,
    }
}

smithay::delegate_dispatch2!(RuntimeState);

// Cache peer identity before inserting the socket. Global visibility callbacks
// run under the Wayland backend lock and must never re-enter it for credentials.
fn socket_peer_credentials(stream: &std::os::unix::net::UnixStream) -> Option<libc::ucred> {
    use std::os::fd::AsRawFd;
    let mut credentials = std::mem::MaybeUninit::<libc::ucred>::uninit();
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: getsockopt writes at most size bytes to a correctly sized ucred.
    let status = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            credentials.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 || size as usize != std::mem::size_of::<libc::ucred>() {
        return None;
    }
    // SAFETY: the successful call initialized the complete structure.
    Some(unsafe { credentials.assume_init() })
}

pub(super) fn is_root_client(client: &Client) -> bool {
    client
        .get_data::<handlers::DenialClientState>()
        .is_some_and(|state| state.security_context.is_none() && state.peer_uid == Some(0))
}

/// Root, or the user the session runs as (never a sandboxed client).
pub(super) fn is_session_user_client(client: &Client) -> bool {
    // SAFETY: getuid has no preconditions.
    let session_uid = unsafe { libc::getuid() };
    client
        .get_data::<handlers::DenialClientState>()
        .filter(|state| state.security_context.is_none())
        .and_then(|state| state.peer_uid)
        .is_some_and(|uid| uid == 0 || uid == session_uid)
}

#[cfg(test)]
pub(super) fn fingerprint_test_client(uid: Option<u32>) -> Arc<dyn ClientData> {
    let mut data = handlers::DenialClientState::default();
    data.peer_uid = uid;
    Arc::new(data)
}
