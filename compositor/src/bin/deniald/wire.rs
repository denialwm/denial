//! Denial's versioned FlatBuffers bridge between the Flutter shell and Rust.
//!
//! The schema is shared with the current runtime.  Incoming data is always
//! bounded and verified before it is inspected; generated unchecked accessors
//! never see bytes supplied directly by Flutter.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use denial_stagecraft::fast_map::{
    FastHashMap as HashMap, FastHashSet as HashSet, set_with_capacity,
};
use std::error::Error;
use std::ffi::CStr;
use std::fmt;

use denial_core::topology::{AtlasPlan, OutputId, SCALE_BASE, TopologySnapshot};
use flatbuffers::{FlatBufferBuilder, WIPOffset};

use super::native_shortcut::{
    MAX_SHORTCUTS, MAX_SPAWN_ARGUMENTS, ShortcutAction, ShortcutBinding, ShortcutInputCategory,
    ShortcutInputDefinition, ShortcutInputKind, ShortcutTarget, ShortcutValidation,
};
use super::notification_server::{
    Notification, NotificationEvent, NotificationEventKind, NotificationUrgency,
};
use super::options::{
    EdgeReservation, MAX_MAXIMIZE_PADDING, MAX_SYSTEM_BAR_THICKNESS, OutputWorkArea,
    SystemBarOptions,
    SystemBarSide, WorkAreaOptions,
};
use super::settings::{KeyboardLayout, KeyboardSettings, MouseSettings, TouchpadSettings};
use super::wayland_frontend::SoftwareKeyboardState;
use super::xembed_tray_protocol::{
    XEmbedTrayAction, XEmbedTrayCommand, XEmbedTrayEvent, XEmbedTrayEventKind,
};

#[allow(
    clippy::all,
    clippy::undocumented_unsafe_blocks,
    dead_code,
    deprecated,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    mismatched_lifetime_syntaxes,
    unsafe_op_in_unsafe_fn,
    unused_imports
)]
mod generated {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../protocol/generated/rust/denial_generated.rs"
    ));
}

use generated::denial::wire as fb;

#[path = "wire/decode.rs"]
mod decode;
#[path = "wire/encode.rs"]
mod encode;

use decode::validate_notification_event;
use encode::{encode_display_layout, encode_windows_response};

#[cfg(test)]
pub(super) fn validate_cursor_state(state: &CursorStateDescription) -> Result<(), WireError> {
    encode::validate_cursor_state(state)
}

pub(super) fn validate_cursor_state_payload(
    state: &CursorStateDescription,
) -> Result<(), WireError> {
    encode::validate_cursor_state_payload(state)
}

pub const TO_NATIVE_CHANNEL: &str = "denial/wire/to_native";
pub const TO_FLUTTER_CHANNEL: &CStr = c"denial/wire/to_flutter";

const PROTOCOL_VERSION: u16 = 1;
const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
const MIN_ENVELOPE_BYTES: usize = 12;
const MAX_STRING_BYTES: usize = 4096;
const MAX_WINDOWS: usize = 4096;
const MAX_REGIONS: usize = 8192;
const MAX_SURFACES: usize = 32768;
const MAX_PENDING_WINDOW_COMMANDS: usize = 4096;
const MAX_PENDING_KEYBOARD_COMMANDS: usize = 256;
const MAX_PENDING_NOTIFICATION_COMMANDS: usize = 256;
const MAX_PENDING_XEMBED_TRAY_COMMANDS: usize = 256;
const MAX_PENDING_SETTINGS_COMMANDS: usize = 64;
const MAX_PENDING_WIDGET_COMMANDS: usize = 1024;
const MAX_WIDGETS: usize = 256;
const MAX_WIDGET_SIZES: usize = 16;
const MAX_WIDGET_GESTURE_REGIONS: usize = 64;
const MAX_WIDGET_ID_BYTES: usize = 128;
const MAX_WIDGET_KIND_BYTES: usize = 256;
const MAX_SETTINGS_DOCUMENT_BYTES: usize = 256 * 1024;
const MAX_LOCAL_APP_ID_BYTES: usize = 256;
const MAX_LOCAL_WINDOW_TITLE_BYTES: usize = 1024;
const MAX_SHORTCUT_INPUTS: usize = 256;
const WINDOW_PLACEMENT_PACKET_BYTES: usize = 80;
const KEYBOARD_CTRL: u32 = 1 << 0;
const KEYBOARD_PRESSED: u32 = 1 << 1;
const KEYBOARD_RELEASED: u32 = 1 << 2;
const KEYBOARD_PHASE_MASK: u32 = KEYBOARD_PRESSED | KEYBOARD_RELEASED;
const KEYBOARD_FLAGS_MASK: u32 = KEYBOARD_CTRL | KEYBOARD_PHASE_MASK;
const MAX_KEYBOARD_PANEL_HEIGHT: u32 = 16_384;
const MAX_KEYBOARD_PANEL_DURATION_MS: u32 = 10_000;
/// Longest word the keyboard asks suggestions for, in characters.
const MAX_PREDICTION_WORD_CHARS: usize = 64;
/// A swipe of several seconds at a 240 Hz touch rate.
const MAX_SWIPE_SAMPLES: usize = 4096;
const MAX_PREDICTION_SUGGESTIONS: usize = 16;

pub const INPUT_LAYOUT_KEYBOARD_CAPTURE: u32 = 1 << 0;
pub const INPUT_LAYOUT_EXCLUSIVE_SHELL: u32 = 1 << 1;
pub const INPUT_LAYOUT_OBSERVE_CLIENT_POINTER_PRESSES: u32 = 1 << 2;
pub const INPUT_LAYOUT_PRESENTATION_SPECIFIED: u32 = 1 << 3;
pub const INPUT_LAYOUT_MOBILE_PRESENTATION: u32 = 1 << 4;
pub const INPUT_WINDOW_VISIBLE: u32 = 1 << 0;
pub const INPUT_WINDOW_HIT_TEST_DISABLED: u32 = 1 << 1;
pub const INPUT_WINDOW_GEOMETRY_LOCKED: u32 = 1 << 2;
pub const INPUT_WINDOW_SHARED_TOUCH: u32 = 1 << 3;

pub const WIDGET_STATUS_TIME_SENSITIVE: u32 = 1 << 0;
pub const WIDGET_STATUS_RECONFIGURABLE: u32 = 1 << 1;
pub const WIDGET_APPEARANCE_ON_LIGHT_BACKGROUND: u32 = 1 << 0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InputRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowGeometry {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Where a window is, as a rule the compositor resolves to pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WindowPlace {
    /// A floating rectangle: the window's outer frame in scene coordinates.
    Free(WindowGeometry),
    /// A share of one output's work area, each component within 0..1. The
    /// whole area is maximize.
    Area {
        monitor_id: Option<i64>,
        share: WindowGeometry,
    },
    /// The whole of one output.
    Fullscreen { monitor_id: Option<i64> },
    /// Back to the free place the window had before Area or Fullscreen.
    Restore,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowPlaceStatus {
    Applied,
    Adjusted,
    Refused,
}

/// The answer to one place request. Both rectangles are in scene
/// coordinates: `frame` is the window's outer rectangle and `geometry` its
/// content.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowPlaceResult {
    pub request_id: u64,
    pub window_id: u64,
    pub status: WindowPlaceStatus,
    pub frame: WindowGeometry,
    pub geometry: WindowGeometry,
    pub monitor_id: i64,
}

/// The frame the shell draws around a decorated window's content, in logical
/// pixels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowFrameMargins {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

pub const WINDOW_RESIZE_TOP: u32 = 1 << 0;
pub const WINDOW_RESIZE_BOTTOM: u32 = 1 << 1;
pub const WINDOW_RESIZE_LEFT: u32 = 1 << 2;
pub const WINDOW_RESIZE_RIGHT: u32 = 1 << 3;

#[derive(Clone, Debug, PartialEq)]
pub enum WindowCommand {
    CreateLocal {
        app_id: String,
        title: String,
        geometry: WindowGeometry,
    },
    Close {
        window_id: u64,
    },
    Focus {
        window_id: u64,
    },
    Minimize {
        window_id: u64,
    },
    /// The system Back action, as Android's navigation bar sends it.
    NavigateBack {
        window_id: u64,
    },
    Configure {
        window_id: u64,
        geometry: WindowGeometry,
        exact: bool,
        layout_drop: bool,
    },
    SwitchWorkspace {
        monitor_id: i64,
        workspace_id: u8,
    },
    MoveToWorkspace {
        window_id: u64,
        monitor_id: Option<i64>,
        workspace_id: u8,
        follow: bool,
    },
    /// Between the phone and a desk output.
    MoveToOutput {
        window_id: u64,
        monitor_id: i64,
    },
    /// Overview drop onto one workspace of an output, which may be hidden.
    /// `geometry` is the dragged preview in that workspace's own coordinates;
    /// its centre resolves to a layout-owned tile operation.
    DropOnWorkspace {
        window_id: u64,
        monitor_id: i64,
        workspace_id: u8,
        geometry: WindowGeometry,
    },
    /// Plans [`WindowCommand::DropOnWorkspace`] without committing it. A
    /// missing geometry ends the preview.
    PreviewWorkspaceDrop {
        window_id: u64,
        monitor_id: i64,
        workspace_id: u8,
        geometry: Option<WindowGeometry>,
    },
    /// The hold a desktop pet the user drags would take if let go now: the
    /// window's object id, one protocol hold value and the share along an
    /// edge. None leaves it free.
    HoldPet {
        pet_id: u64,
        hold: Option<(u64, u32, f64)>,
    },
    /// A held desktop pet moves on screen at this velocity, logical px/s.
    CarryPet {
        pet_id: u64,
        velocity_x: f64,
        velocity_y: f64,
    },
    /// Places one window by rule, or only resolves the rule when `apply` is
    /// false. Always answered with a [`WindowPlaceResult`] for `request_id`.
    Place {
        window_id: u64,
        request_id: u64,
        place: WindowPlace,
        apply: bool,
    },
    /// Hands the pointer press the shell holds to a compositor-owned move.
    BeginMove {
        window_id: u64,
    },
    /// The same for a resize of the edges in `edges` (`WINDOW_RESIZE_*`).
    BeginResize {
        window_id: u64,
        edges: u32,
    },
    /// The frame the shell draws around every window it decorates, and the
    /// one it draws around a maximized window when that differs: on every
    /// output, or with `monitor_id` on that output only, where it stands over
    /// the frame for every output.
    ConfigureFrame {
        monitor_id: Option<i64>,
        margins: WindowFrameMargins,
        maximized: Option<WindowFrameMargins>,
    },
    /// Joins `window_id` into `target_window_id`'s mobile split group.
    JoinSplitGroup {
        window_id: u64,
        target_window_id: u64,
        direction: Option<super::window_layout::LayoutDirection>,
    },
    /// Detaches `window_id` from its mobile split group.
    LeaveSplitGroup {
        window_id: u64,
    },
    /// Updates one divider's split ratio in a mobile split group.
    ResizeSplitDivider {
        group_id: u64,
        path: u64,
        ratio: f64,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyboardKeyPhase {
    Tap,
    Pressed,
    Released,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KeyboardCommand {
    DismissPanel {
        activation_serial: u64,
    },
    /// The keyboard panel starts moving to `height` logical pixels, zero
    /// when hidden, over `duration_ms`.
    PanelMotion {
        height: u32,
        duration_ms: u32,
    },
    Text(String),
    Key {
        key: String,
        ctrl: bool,
        phase: KeyboardKeyPhase,
    },
    /// Replaces `replaced`, the text just before the cursor, with `text`.
    Replace {
        replaced: String,
        text: String,
    },
    /// Switches to the next configured keyboard layout.
    NextLayout,
    /// Copies the focused client or shell editor's current selection.
    Copy,
    /// Cuts the focused editor's current selection.
    Cut,
    /// Pastes the active clipboard contents into the focused editor or client.
    Paste,
    /// Selects all text in the focused editor or client.
    SelectAll,
}

/// Pointer settings the shell edits, and whether a device of each kind exists.
#[derive(Clone, Copy, Debug)]
pub struct InputDeviceSettings<'a> {
    pub has_touchpad: bool,
    pub touchpad: &'a TouchpadSettings,
    pub has_mouse: bool,
    pub mouse: &'a MouseSettings,
}

/// The word the software keyboard is typing, for suggestions.
#[derive(Clone, Debug, PartialEq)]
pub struct TextPredictionRequest {
    pub serial: u64,
    pub word: String,
    /// One per character when present: where its key was hit, in key
    /// pitches from the key's center.
    pub touches: Vec<Option<(f32, f32)>>,
    pub manual_capital: bool,
    /// A swipe across the letters instead of a typed word, which is then
    /// empty; see [`SwipeSample`].
    pub swipe: Vec<SwipeSample>,
}

/// One sample of a swipe's path: `x` in letter pitches right of the center
/// of the top letter row's first key, `y` in row pitches below it, `ms`
/// since the finger landed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SwipeSample {
    pub x: f32,
    pub y: f32,
    pub ms: u32,
}

/// Suggestions for the newest [`TextPredictionRequest`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextPrediction {
    pub serial: u64,
    pub word: String,
    pub correction: Option<String>,
    pub suggestions: Vec<String>,
    pub languages: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SettingsCommand {
    ReadDocument {
        request_id: u64,
    },
    WriteDocument {
        request_id: u64,
        expected_revision: u64,
        document: String,
    },
    ReadKeyboard {
        request_id: u64,
    },
    ConfigureKeyboard {
        request_id: u64,
        expected_revision: u64,
        keyboard: KeyboardSettings,
    },
    ReadShortcuts {
        request_id: u64,
    },
    ValidateShortcut {
        request_id: u64,
        shortcut: ShortcutBinding,
        existing_shortcut: Option<String>,
    },
    AddShortcut {
        request_id: u64,
        expected_revision: u64,
        shortcut: ShortcutBinding,
    },
    UpdateShortcut {
        request_id: u64,
        expected_revision: u64,
        existing_shortcut: String,
        shortcut: ShortcutBinding,
    },
    RemoveShortcut {
        request_id: u64,
        expected_revision: u64,
        shortcut: String,
    },
    RestoreShortcuts {
        request_id: u64,
        expected_revision: u64,
    },
    ReadInputDevices {
        request_id: u64,
    },
    ConfigureTouchpad {
        request_id: u64,
        expected_revision: u64,
        touchpad: TouchpadSettings,
    },
    ConfigureMouse {
        request_id: u64,
        expected_revision: u64,
        mouse: MouseSettings,
    },
}

impl WindowCommand {
    pub fn window_id(&self) -> Option<u64> {
        match self {
            Self::CreateLocal { .. } => None,
            Self::SwitchWorkspace { .. } => None,
            Self::HoldPet { .. }
            | Self::CarryPet { .. }
            | Self::ConfigureFrame { .. }
            | Self::JoinSplitGroup { .. }
            | Self::LeaveSplitGroup { .. }
            | Self::ResizeSplitDivider { .. } => None,
            Self::Place { window_id, .. }
            | Self::BeginMove { window_id }
            | Self::BeginResize { window_id, .. }
            | Self::Close { window_id }
            | Self::Focus { window_id }
            | Self::Minimize { window_id }
            | Self::NavigateBack { window_id }
            | Self::Configure { window_id, .. }
            | Self::MoveToWorkspace { window_id, .. }
            | Self::MoveToOutput { window_id, .. }
            | Self::DropOnWorkspace { window_id, .. }
            | Self::PreviewWorkspaceDrop { window_id, .. } => Some(*window_id),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowAction {
    Minimize,
    Maximize,
    Fullscreen,
    Restore,
    // Retained for wire compatibility and explicit UI toggles. Native
    // shortcuts use idempotent Maximize/Restore transitions.
    #[allow(dead_code)]
    ToggleMaximize,
    ToggleFullscreen,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellAction {
    #[allow(dead_code)]
    Applications,
    Dashboard,
    #[allow(dead_code)]
    Overview,
    OpenOverview,
    CloseOverview,
    #[allow(dead_code)]
    WindowSwitcherNext,
    #[allow(dead_code)]
    WindowSwitcherPrevious,
    #[allow(dead_code)]
    WindowSwitcherEnd,
    Clipboard,
    ScreenshotRegion,
    ScreenshotTextureReady,
    ScreenshotDone,
    ClientPointerPressed,
    Wallpaper,
    OpenSettings,
    WorkspaceChanged,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    ScreenshotCaptured,
    LockScreenEditor,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NotificationCommand {
    Dismiss {
        notification_id: u32,
    },
    InvokeAction {
        notification_id: u32,
        action_key: String,
    },
    InvokeDefault {
        notification_id: u32,
    },
}

impl ShellAction {
    fn wire(self) -> fb::ShellActionKind {
        match self {
            Self::Applications => fb::ShellActionKind::Applications,
            Self::Dashboard => fb::ShellActionKind::Dashboard,
            Self::Overview => fb::ShellActionKind::Overview,
            Self::OpenOverview => fb::ShellActionKind::OpenOverview,
            Self::CloseOverview => fb::ShellActionKind::CloseOverview,
            Self::WindowSwitcherNext => fb::ShellActionKind::WindowSwitcherNext,
            Self::WindowSwitcherPrevious => fb::ShellActionKind::WindowSwitcherPrevious,
            Self::WindowSwitcherEnd => fb::ShellActionKind::WindowSwitcherEnd,
            Self::Clipboard => fb::ShellActionKind::Clipboard,
            Self::ScreenshotRegion => fb::ShellActionKind::ScreenshotRegion,
            Self::ScreenshotTextureReady => fb::ShellActionKind::ScreenshotTextureReady,
            Self::ScreenshotDone => fb::ShellActionKind::ScreenshotDone,
            Self::ClientPointerPressed => fb::ShellActionKind::ClientPointerPressed,
            Self::Wallpaper => fb::ShellActionKind::Wallpaper,
            Self::OpenSettings => fb::ShellActionKind::OpenSettings,
            Self::WorkspaceChanged => fb::ShellActionKind::WorkspaceChanged,
            Self::FocusLeft => fb::ShellActionKind::FocusLeft,
            Self::FocusRight => fb::ShellActionKind::FocusRight,
            Self::FocusUp => fb::ShellActionKind::FocusUp,
            Self::FocusDown => fb::ShellActionKind::FocusDown,
            Self::ScreenshotCaptured => fb::ShellActionKind::ScreenshotCaptured,
            Self::LockScreenEditor => fb::ShellActionKind::LockScreenEditor,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum WindowPlacementPhase {
    Begin = 0,
    Update = 1,
    End = 2,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum WindowPlacementChange {
    Move = 0,
    Resize = 1,
    /// Presentation-only displacement used while previewing a layout drop.
    LayoutPreview = 2,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowPlacement {
    pub window_id: u64,
    pub monitor_id: i64,
    pub workspace_id: i64,
    pub phase: WindowPlacementPhase,
    pub change: WindowPlacementChange,
    pub geometry: WindowGeometry,
}

impl WindowAction {
    fn wire(self) -> fb::WindowActionKind {
        match self {
            Self::Minimize => fb::WindowActionKind::Minimize,
            Self::Maximize => fb::WindowActionKind::Maximize,
            Self::Fullscreen => fb::WindowActionKind::Fullscreen,
            Self::Restore => fb::WindowActionKind::Restore,
            Self::ToggleMaximize => fb::WindowActionKind::ToggleMaximize,
            Self::ToggleFullscreen => fb::WindowActionKind::ToggleFullscreen,
        }
    }
}

impl InputRect {
    pub fn contains(self, x: f64, y: f64) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }

    pub fn map_to(self, target: Self, x: f64, y: f64) -> (f64, f64) {
        let normalized_x = (x - self.x) / self.width;
        let normalized_y = (y - self.y) / self.height;
        (
            target.x + normalized_x * target.width,
            target.y + normalized_y * target.height,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InputWindowRegion {
    pub object_id: u64,
    pub surface_id: u64,
    pub window_id: u64,
    pub rect: InputRect,
    pub source_rect: InputRect,
    pub z: i32,
    pub flags: u32,
}

impl InputWindowRegion {
    pub fn visible(&self) -> bool {
        self.flags & INPUT_WINDOW_VISIBLE != 0
    }

    pub fn hit_test_enabled(&self) -> bool {
        self.flags & INPUT_WINDOW_HIT_TEST_DISABLED == 0
    }

    /// Flutter owns the window's current geometry (shell fullscreen). Native
    /// move/resize bindings must not tear that state down behind the shell.
    pub fn geometry_locked(&self) -> bool {
        self.flags & INPUT_WINDOW_GEOMETRY_LOCKED != 0
    }

    /// Touch contacts on this region are delivered to the client surface while
    /// Flutter simultaneously observes them so the shell's gesture arena can
    /// claim drags or long presses with per-instance cancellation.
    pub fn shared_touch(&self) -> bool {
        self.flags & INPUT_WINDOW_SHARED_TOUCH != 0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputEdge {
    Left,
    Right,
    Top,
    Bottom,
}

/// A touch starting in `rect` over a client stays with that client until it
/// travels inward from `edge`; the shell then claims it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeSwipeRegion {
    pub rect: InputRect,
    pub edge: InputEdge,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InputLayoutSnapshot {
    pub epoch: u64,
    pub flags: u32,
    pub shell_regions: Vec<InputRect>,
    pub software_keyboard_regions: Vec<InputRect>,
    pub edge_swipe_regions: Vec<EdgeSwipeRegion>,
    pub windows: Vec<InputWindowRegion>,
    pub visible_surface_ids: Vec<u64>,
}

impl InputLayoutSnapshot {
    pub fn keyboard_capture(&self) -> bool {
        self.flags & INPUT_LAYOUT_KEYBOARD_CAPTURE != 0
    }

    pub fn exclusive_shell(&self) -> bool {
        self.flags & INPUT_LAYOUT_EXCLUSIVE_SHELL != 0
    }

    pub fn observes_client_pointer_presses(&self) -> bool {
        self.flags & INPUT_LAYOUT_OBSERVE_CLIENT_POINTER_PRESSES != 0
    }

    pub fn mobile_presentation(&self) -> Option<bool> {
        (self.flags & INPUT_LAYOUT_PRESENTATION_SPECIFIED != 0)
            .then_some(self.flags & INPUT_LAYOUT_MOBILE_PRESENTATION != 0)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SurfaceLayerDescription {
    pub surface_id: u64,
    pub parent_surface_id: u64,
    pub popup_root_surface_id: u64,
    pub role: SurfaceRoleDescription,
    pub texture_id: u64,
    pub width: u32,
    pub height: u32,
    pub surface_x: f64,
    pub surface_y: f64,
    pub surface_width: f64,
    pub surface_height: f64,
    pub texture_source_x: f64,
    pub texture_source_y: f64,
    pub texture_source_width: f64,
    pub texture_source_height: f64,
    pub transform: u32,
    pub scale_120: u32,
    pub composition_order: u32,
    pub opacity: f32,
    pub opaque: bool,
    /// A popup root's declared xdg window geometry in surface-local logical
    /// coordinates, when it excludes part of the surface (a client shadow).
    pub window_geometry: Option<WindowGeometry>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CursorStateKind {
    Hidden,
    Named,
    Surface,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CursorStateDescription {
    pub epoch: u64,
    pub kind: CursorStateKind,
    pub shape: String,
    pub hotspot_x: f64,
    pub hotspot_y: f64,
    pub surfaces: Vec<SurfaceLayerDescription>,
    pub drag_active: bool,
    pub drag_surfaces: Vec<SurfaceLayerDescription>,
}

impl CursorStateDescription {
    pub fn hidden() -> Self {
        Self {
            epoch: 0,
            kind: CursorStateKind::Hidden,
            shape: String::new(),
            hotspot_x: 0.0,
            hotspot_y: 0.0,
            surfaces: Vec::new(),
            drag_active: false,
            drag_surfaces: Vec::new(),
        }
    }

    pub fn named(shape: impl Into<String>) -> Self {
        Self {
            epoch: 0,
            kind: CursorStateKind::Named,
            shape: shape.into(),
            hotspot_x: 0.0,
            hotspot_y: 0.0,
            surfaces: Vec::new(),
            drag_active: false,
            drag_surfaces: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SurfaceRoleDescription {
    Root,
    Subsurface,
    Popup,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowContentKind {
    SurfaceTree,
    LocalFlutter,
    LayerShellBackground,
    LayerShellBottom,
    LayerShellTop,
    LayerShellOverlay,
    PopupSurface,
}

impl WindowContentKind {
    pub const fn is_layer_shell(self) -> bool {
        matches!(
            self,
            Self::LayerShellBackground
                | Self::LayerShellBottom
                | Self::LayerShellTop
                | Self::LayerShellOverlay
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowOpacityClass {
    ContentTranslucent,
    BorderAlphaOnly,
    FullyOpaque,
}

impl WindowContentKind {
    fn wire(self) -> fb::WindowContentKind {
        match self {
            Self::SurfaceTree => fb::WindowContentKind::SurfaceTree,
            Self::LocalFlutter => fb::WindowContentKind::LocalFlutter,
            Self::LayerShellBackground => fb::WindowContentKind::LayerShellBackground,
            Self::LayerShellBottom => fb::WindowContentKind::LayerShellBottom,
            Self::LayerShellTop => fb::WindowContentKind::LayerShellTop,
            Self::LayerShellOverlay => fb::WindowContentKind::LayerShellOverlay,
            Self::PopupSurface => fb::WindowContentKind::PopupSurface,
        }
    }
}

impl WindowOpacityClass {
    fn wire(self) -> fb::WindowOpacityClass {
        match self {
            Self::ContentTranslucent => fb::WindowOpacityClass::ContentTranslucent,
            Self::BorderAlphaOnly => fb::WindowOpacityClass::BorderAlphaOnly,
            Self::FullyOpaque => fb::WindowOpacityClass::FullyOpaque,
        }
    }
}

impl SurfaceRoleDescription {
    fn wire(self) -> fb::SurfaceRole {
        match self {
            Self::Root => fb::SurfaceRole::Root,
            Self::Subsurface => fb::SurfaceRole::Subsurface,
            Self::Popup => fb::SurfaceRole::Popup,
        }
    }
}

/// A native merged main-surface image; popups and input retain the real tree.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClientTextureDescription {
    pub texture_id: u64,
    pub width: u32,
    pub height: u32,
    pub source_width: f64,
    pub source_height: f64,
}

impl ClientTextureDescription {
    fn valid(self) -> bool {
        self.texture_id > 0
            && self.texture_id <= i64::MAX as u64
            && self.width > 0
            && self.width <= 8192
            && self.height > 0
            && self.height <= 8192
            && u64::from(self.width) * u64::from(self.height) <= 32 * 1024 * 1024
            && self.source_width.is_finite()
            && self.source_height.is_finite()
            && self.source_width > 0.0
            && self.source_width <= f64::from(self.width)
            && self.source_height > 0.0
            && self.source_height <= f64::from(self.height)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowDescription {
    pub object_id: u64,
    pub surface_id: u64,
    pub window_id: u64,
    pub texture_id: u64,
    pub client_texture: Option<ClientTextureDescription>,
    pub title: String,
    pub app_id: String,
    pub width: u32,
    pub height: u32,
    pub surface_x: f64,
    pub surface_y: f64,
    pub surface_width: f64,
    pub surface_height: f64,
    pub texture_source_x: f64,
    pub texture_source_y: f64,
    pub texture_source_width: f64,
    pub texture_source_height: f64,
    pub geometry_x: f64,
    pub geometry_y: f64,
    pub geometry_width: f64,
    pub geometry_height: f64,
    pub monitor_id: i64,
    pub workspace_id: i64,
    pub transient_parent_id: u64,
    pub minimized: bool,
    pub fullscreen: bool,
    pub maximized: bool,
    pub pinned: bool,
    pub transform: u32,
    pub scale_120: u32,
    pub content_x: f64,
    pub content_y: f64,
    pub content_width: f64,
    pub content_height: f64,
    pub surfaces: Vec<SurfaceLayerDescription>,
    pub suppress_animations: bool,
    pub server_side_decorated: bool,
    pub opacity: f32,
    pub content_kind: WindowContentKind,
    pub opacity_class: WindowOpacityClass,
    /// What the shell knows of this layer surface if it is a desktop pet
    /// (denial-pet-v1).
    pub pet: Option<PetDescription>,
    /// The frame (denial-ambient-v1) this layer surface's picture answers,
    /// if it is the always-on picture: the shell shows it only on the
    /// always-on display. Zero before its first answer.
    pub ambient: Option<u32>,
    /// The client lays the window out around the on-screen keyboard
    /// (denial-insets-v1), or deniald resizes it above the keyboard
    /// (`osk.resizeApps`), so the mobile shell does not lift it.
    pub keyboard_inset: bool,
    /// The client draws its own title bar; the shell's frame leaves its
    /// title bar out.
    pub client_title_bar: bool,
    /// The client asked for the user and has not had the focus since.
    pub wants_attention: bool,
    /// Non-zero when this mobile window belongs to a compositor split group.
    pub split_group_id: u64,
    /// The way the scrolling layout moves this window, if it places it.
    pub scroll_axis: Option<super::window_layout::LayoutAxis>,
}

/// One internal seam between two subtrees of a mobile split group.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SplitDividerDescription {
    pub group_id: u64,
    pub path: u64,
    /// 0 = horizontal split (vertical bar), 1 = vertical split (horizontal bar).
    pub axis: u8,
    pub ratio: f64,
    pub rect: WindowGeometry,
    pub bounds: WindowGeometry,
    pub first_window_id: u64,
    pub second_window_id: u64,
}

/// A desktop pet (denial-pet-v1) as the shell knows it. A held pet is drawn
/// and hit with its window. See the pet fields of `Window` in denial.fbs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PetDescription {
    /// The protocol holds it accepts, or-ed.
    pub holds: u32,
    /// The point it holds on by, in its own logical coordinates.
    pub anchor_x: f64,
    pub anchor_y: f64,
    /// Whether it stacks just below its window while held.
    pub below: bool,
    /// Whether the user is dragging it.
    pub dragged: bool,
    /// The window holding it, by its object id, the protocol hold value and
    /// the share along an edge. While dragged, the hold it takes if let go.
    pub held: Option<(u64, u32, f64)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WidgetAxis {
    Vertical,
    Horizontal,
}

impl WidgetAxis {
    pub(super) fn wire(self) -> fb::WidgetAxis {
        match self {
            Self::Vertical => fb::WidgetAxis::Vertical,
            Self::Horizontal => fb::WidgetAxis::Horizontal,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WidgetStatus {
    #[default]
    Loading,
    Ready,
    NeedsSetup,
    Unavailable,
    Gone,
}

impl WidgetStatus {
    pub(super) fn wire(self) -> fb::WidgetStatus {
        match self {
            Self::Loading => fb::WidgetStatus::Loading,
            Self::Ready => fb::WidgetStatus::Ready,
            Self::NeedsSetup => fb::WidgetStatus::NeedsSetup,
            Self::Unavailable => fb::WidgetStatus::Unavailable,
            Self::Gone => fb::WidgetStatus::Gone,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WidgetState {
    #[default]
    Frozen,
    Live,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WidgetGestureRegion {
    pub axis: WidgetAxis,
    pub rect: InputRect,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WidgetSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WidgetDescription {
    pub widget_id: u64,
    pub instance_id: String,
    pub provider_id: String,
    pub kind: String,
    pub surface_id: u64,
    pub texture_id: u64,
    pub width: u32,
    pub height: u32,
    pub surface_width: f64,
    pub surface_height: f64,
    pub texture_source_x: f64,
    pub texture_source_y: f64,
    pub texture_source_width: f64,
    pub texture_source_height: f64,
    pub transform: u32,
    pub scale_120: u32,
    pub surfaces: Vec<SurfaceLayerDescription>,
    pub status: WidgetStatus,
    pub status_flags: u32,
    pub live_surface: bool,
    pub source_connected: bool,
    pub gesture_regions: Vec<WidgetGestureRegion>,
    pub snapshot_path: Option<String>,
    pub snapshot_generation: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WidgetInstanceSpec {
    pub instance_id: String,
    pub provider_id: String,
    pub kind: String,
    pub width: u32,
    pub height: u32,
    pub sizes: Vec<WidgetSize>,
    pub state: WidgetState,
    pub appearance_flags: u32,
    pub monitor_id: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum WidgetCommand {
    SyncInstances {
        authoritative: bool,
        instances: Vec<WidgetInstanceSpec>,
    },
    CreateInstance {
        instance: WidgetInstanceSpec,
    },
    Configure {
        instance_id: String,
        width: u32,
        height: u32,
        monitor_id: Option<i64>,
    },
    UpdateSizes {
        instance_id: String,
        sizes: Vec<WidgetSize>,
    },
    SetState {
        instance_id: String,
        state: WidgetState,
        monitor_id: Option<i64>,
    },
    SetAppearance {
        instance_id: String,
        flags: u32,
    },
    Reconfigure {
        instance_id: String,
    },
    Remove {
        instance_id: String,
    },
    RequestPreview {
        provider_id: String,
        widget_kind: String,
        width: u32,
        height: u32,
        scale_120: u32,
        serial: u32,
    },
    RefreshCatalog {
        provider_id: Option<String>,
    },
    ClaimTouch {
        widget_id: u64,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WidgetEvent {
    SourceConnected {
        provider_id: String,
    },
    SourceDisconnected {
        provider_id: String,
    },
    CatalogChanged {
        provider_id: String,
        generation: u32,
    },
    PreviewReady {
        provider_id: String,
        serial: u32,
        widget_kind: String,
    },
    PreviewFailed {
        provider_id: String,
        serial: u32,
        widget_kind: String,
    },
}

#[derive(Debug)]
pub enum WireError {
    Size(usize),
    Identifier,
    FlatBuffer(flatbuffers::InvalidFlatbuffer),
    Version(u16),
    Sequence,
    RequestId,
    Payload,
    Enumeration,
    Flags,
    String,
    Count,
    Identity,
    Geometry,
    Ordering,
    Direction(fb::Payload),
    Request(fb::WindowRequestKind),
    Topology(&'static str),
}

impl fmt::Display for WireError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Size(size) => write!(formatter, "invalid Denial wire message size {size}"),
            Self::Identifier => formatter.write_str("Denial wire identifier is not DENW"),
            Self::FlatBuffer(error) => write!(formatter, "invalid Denial FlatBuffer: {error}"),
            Self::Version(version) => {
                write!(formatter, "unsupported Denial wire version {version}")
            }
            Self::Sequence => formatter.write_str("Denial wire sequence must be non-zero"),
            Self::RequestId => formatter.write_str("Denial request id must be non-zero"),
            Self::Payload => formatter.write_str("Denial wire payload is missing"),
            Self::Enumeration => formatter.write_str("Denial wire enum value is invalid"),
            Self::Flags => formatter.write_str("Denial wire flags contain unknown bits"),
            Self::String => formatter.write_str("Denial wire string is missing or invalid"),
            Self::Count => formatter.write_str("Denial wire collection exceeds its limit"),
            Self::Identity => {
                formatter.write_str("Denial wire identity must be non-zero and unique")
            }
            Self::Geometry => formatter.write_str("Denial wire geometry is invalid"),
            Self::Ordering => formatter.write_str("Denial input regions are not topmost-first"),
            Self::Direction(payload) => {
                write!(
                    formatter,
                    "unexpected Flutter-to-native payload {payload:?}"
                )
            }
            Self::Request(kind) => write!(formatter, "unsupported window request {kind:?}"),
            Self::Topology(reason) => write!(formatter, "invalid display topology: {reason}"),
        }
    }
}

impl Error for WireError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::FlatBuffer(error) => Some(error),
            _ => None,
        }
    }
}

/// State for the ordered native-to-Flutter stream.
pub struct WireBridge {
    snapshot: TopologySnapshot,
    atlas: AtlasPlan,
    work_area: WorkAreaOptions,
    windows: Vec<WindowDescription>,
    widgets: Vec<WidgetDescription>,
    split_dividers: Vec<SplitDividerDescription>,
    windows_revision: Option<u64>,
    window_deltas: bool,
    restored_window_ids: Vec<u64>,
    /// Windows left out of the snapshot because they failed validation; a
    /// window is logged once when it starts failing, not every revision.
    rejected_window_ids: Vec<u64>,
    active_workspaces: BTreeMap<i64, u8>,
    // Flutter copies platform-channel payloads during the synchronous engine
    // call. Keep one builder alive here and lend its finished tail until the
    // next mutable bridge operation, eliminating both builder churn and the
    // former finished_data().to_vec() copy.
    outbound_builder: FlatBufferBuilder<'static>,
    pending_input_layout: Option<InputLayoutSnapshot>,
    input_layout_scratch: InputLayoutSnapshot,
    input_layout_identities_scratch: HashSet<u64>,
    window_surface_ids_scratch: HashSet<u64>,
    snapshot_surface_ids_scratch: HashSet<u64>,
    previous_window_index_scratch: HashMap<u64, usize>,
    changed_window_indices_scratch: Vec<usize>,
    window_order_scratch: Vec<u64>,
    restored_window_ids_scratch: Vec<u64>,
    snapshot_windows_scratch: Vec<WIPOffset<fb::Window<'static>>>,
    snapshot_surface_layers_scratch: Vec<WIPOffset<fb::SurfaceLayer<'static>>>,
    pending_window_commands: VecDeque<WindowCommand>,
    pending_keyboard_commands: VecDeque<KeyboardCommand>,
    pending_text_prediction: Option<TextPredictionRequest>,
    pending_notification_commands: VecDeque<NotificationCommand>,
    pending_xembed_tray_commands: VecDeque<XEmbedTrayCommand>,
    pending_settings_commands: VecDeque<SettingsCommand>,
    pending_widget_commands: VecDeque<WidgetCommand>,
    pending_theme_accent: Option<u32>,
    pending_plugin_actions: Option<crate::plugin_actions::ActionCatalog>,
    pending_settings_pages: Option<Vec<serde_json::Value>>,
    pending_window_rules: Option<Vec<crate::wayland_frontend::WindowRule>>,
    pending_work_area: Option<WorkAreaOptions>,
    next_sequence: u64,
}

impl WireBridge {
    pub fn new(
        snapshot: &TopologySnapshot,
        atlas: &AtlasPlan,
        work_area: WorkAreaOptions,
    ) -> Result<Self, WireError> {
        validate_topology(snapshot, atlas)?;
        let active_workspaces = snapshot
            .outputs
            .iter()
            .map(|output| {
                monitor_id(output.id)
                    .map(|monitor_id| (monitor_id, 1))
                    .ok_or(WireError::Topology("monitor id exceeds i64"))
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        Ok(Self {
            snapshot: snapshot.clone(),
            atlas: atlas.clone(),
            work_area,
            windows: Vec::new(),
            widgets: Vec::new(),
            split_dividers: Vec::new(),
            windows_revision: None,
            window_deltas: false,
            restored_window_ids: Vec::new(),
            rejected_window_ids: Vec::new(),
            active_workspaces,
            outbound_builder: FlatBufferBuilder::with_capacity(1024),
            pending_input_layout: None,
            input_layout_scratch: InputLayoutSnapshot::default(),
            input_layout_identities_scratch: HashSet::default(),
            window_surface_ids_scratch: HashSet::default(),
            snapshot_surface_ids_scratch: HashSet::default(),
            previous_window_index_scratch: HashMap::default(),
            changed_window_indices_scratch: Vec::new(),
            window_order_scratch: Vec::new(),
            restored_window_ids_scratch: Vec::new(),
            snapshot_windows_scratch: Vec::new(),
            snapshot_surface_layers_scratch: Vec::new(),
            pending_window_commands: VecDeque::new(),
            pending_keyboard_commands: VecDeque::new(),
            pending_text_prediction: None,
            pending_notification_commands: VecDeque::new(),
            pending_xembed_tray_commands: VecDeque::new(),
            pending_settings_commands: VecDeque::new(),
            pending_widget_commands: VecDeque::new(),
            pending_theme_accent: None,
            pending_plugin_actions: None,
            pending_settings_pages: None,
            pending_window_rules: None,
            pending_work_area: None,
            next_sequence: 1,
        })
    }

    pub fn window_ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.windows
            .iter()
            .filter(|window| !window.content_kind.is_layer_shell())
            .map(|window| window.window_id)
    }

    pub fn window_descriptions(&self) -> &[WindowDescription] {
        &self.windows
    }

    #[cfg(test)]
    pub fn widget_descriptions(&self) -> &[WidgetDescription] {
        &self.widgets
    }

    pub fn take_input_layout_update(&mut self) -> Option<InputLayoutSnapshot> {
        self.pending_input_layout.take()
    }

    pub fn recycle_input_layout(&mut self, layout: InputLayoutSnapshot) {
        self.input_layout_scratch = layout;
    }

    pub fn drain_window_commands(&mut self) -> impl Iterator<Item = WindowCommand> + '_ {
        self.pending_window_commands.drain(..)
    }

    pub fn drain_keyboard_commands(&mut self) -> impl Iterator<Item = KeyboardCommand> + '_ {
        self.pending_keyboard_commands.drain(..)
    }

    /// The newest suggestion request; older ones are superseded.
    pub fn take_text_prediction_request(&mut self) -> Option<TextPredictionRequest> {
        self.pending_text_prediction.take()
    }

    pub fn drain_notification_commands(
        &mut self,
    ) -> impl Iterator<Item = NotificationCommand> + '_ {
        self.pending_notification_commands.drain(..)
    }

    pub fn drain_xembed_tray_commands(&mut self) -> impl Iterator<Item = XEmbedTrayCommand> + '_ {
        self.pending_xembed_tray_commands.drain(..)
    }

    pub fn drain_settings_commands(&mut self) -> impl Iterator<Item = SettingsCommand> + '_ {
        self.pending_settings_commands.drain(..)
    }

    pub fn drain_widget_commands(&mut self) -> impl Iterator<Item = WidgetCommand> + '_ {
        self.pending_widget_commands.drain(..)
    }

    pub fn take_plugin_actions(&mut self) -> Option<crate::plugin_actions::ActionCatalog> {
        self.pending_plugin_actions.take()
    }

    pub fn take_settings_pages(&mut self) -> Option<Vec<serde_json::Value>> {
        self.pending_settings_pages.take()
    }

    pub fn take_window_rules(&mut self) -> Option<Vec<crate::wayland_frontend::WindowRule>> {
        self.pending_window_rules.take()
    }

    /// Takes the latest resolved shell accent. Theme state is intentionally
    /// last-writer-wins: wallpaper extraction and setting changes may finish
    /// in the same event-loop turn, and only the final color is observable.
    pub fn take_theme_accent(&mut self) -> Option<u32> {
        self.pending_theme_accent.take()
    }

    /// Takes the latest validated system-bar update. Settings changes are
    /// deliberately last-writer-wins so rapid pointer or keyboard input stays
    /// bounded and applies as one compositor transaction.
    pub fn take_work_area_update(&mut self) -> Option<WorkAreaOptions> {
        self.pending_work_area.take()
    }

    fn take_sequence(&mut self) -> u64 {
        let sequence = self.next_sequence.max(1);
        self.next_sequence = if sequence >= i64::MAX as u64 {
            1
        } else {
            sequence + 1
        };
        sequence
    }
}

fn validate_topology(snapshot: &TopologySnapshot, atlas: &AtlasPlan) -> Result<(), WireError> {
    if snapshot.outputs.is_empty() || snapshot.logical_bounds.is_none() {
        return Err(WireError::Topology("no active outputs"));
    }
    if snapshot.epoch != atlas.topology_epoch {
        return Err(WireError::Topology("snapshot and atlas epochs differ"));
    }
    if atlas.pixel_size.width == 0
        || atlas.pixel_size.height == 0
        || atlas.logical_size.0 <= 0.0
        || atlas.logical_size.1 <= 0.0
        || atlas.engine_scale_120 == 0
    {
        return Err(WireError::Topology("atlas has invalid dimensions"));
    }
    if snapshot.outputs.iter().any(|output| {
        output.name.len() > MAX_STRING_BYTES
            || !atlas.outputs.iter().any(|planned| planned.id == output.id)
            || monitor_id(output.id).is_none()
    }) {
        return Err(WireError::Topology("an output cannot be represented"));
    }
    Ok(())
}

#[cfg(test)]
fn validate_windows(windows: &[WindowDescription]) -> Result<(), WireError> {
    if windows.len() > MAX_WINDOWS {
        return Err(WireError::Count);
    }

    let mut surface_count = 0usize;
    let mut snapshot_surface_ids = HashSet::default();
    let mut window_surface_ids = HashSet::default();
    for window in windows {
        surface_count = surface_count
            .checked_add(window.surfaces.len())
            .ok_or(WireError::Count)?;
        if surface_count > MAX_SURFACES {
            return Err(WireError::Count);
        }
        validate_window(window, &mut window_surface_ids)?;
        snapshot_surface_ids.reserve(window.surfaces.len());
        if window
            .surfaces
            .iter()
            .any(|surface| !snapshot_surface_ids.insert(surface.surface_id))
        {
            return Err(WireError::Identity);
        }
    }
    Ok(())
}

/// Checks one window on its own. `window_surface_ids` is scratch storage.
fn validate_window(
    window: &WindowDescription,
    window_surface_ids: &mut HashSet<u64>,
) -> Result<(), WireError> {
    if window.object_id == 0
        || window.surface_id == 0
        || window.window_id == 0
        || window.width == 0
        || window.height == 0
        || window.title.len() > MAX_STRING_BYTES
        || window.app_id.len() > MAX_STRING_BYTES
        || window.scale_120 == 0
        || window.transform > 7
        || !valid_opacity(window.opacity)
        || [
            window.surface_x,
            window.surface_y,
            window.surface_width,
            window.surface_height,
            window.texture_source_x,
            window.texture_source_y,
            window.texture_source_width,
            window.texture_source_height,
            window.geometry_x,
            window.geometry_y,
            window.geometry_width,
            window.geometry_height,
            window.content_x,
            window.content_y,
            window.content_width,
            window.content_height,
        ]
        .iter()
        .any(|value| !value.is_finite())
        || (window.texture_id > 0
            && (window.texture_source_width <= 0.0 || window.texture_source_height <= 0.0))
        || (!window.surfaces.is_empty()
            && (window.content_width <= 0.0 || window.content_height <= 0.0))
    {
        return Err(WireError::Payload);
    }
    if window.content_kind == WindowContentKind::LocalFlutter
        && (window.texture_id != 0 || !window.surfaces.is_empty())
    {
        return Err(WireError::Payload);
    }

    if window.client_texture.is_some_and(|texture| {
        !texture.valid() || window.content_kind != WindowContentKind::SurfaceTree
    }) {
        return Err(WireError::Payload);
    }

    window_surface_ids.clear();
    window_surface_ids.reserve(window.surfaces.len());
    if window
        .surfaces
        .iter()
        .any(|surface| surface.surface_id == 0 || !window_surface_ids.insert(surface.surface_id))
    {
        return Err(WireError::Identity);
    }

    let mut previous_order = None;
    for surface in &window.surfaces {
        if previous_order.is_some_and(|order| surface.composition_order < order) {
            return Err(WireError::Ordering);
        }
        previous_order = Some(surface.composition_order);

        if surface.transform > 7
            || surface.scale_120 == 0
            || !valid_opacity(surface.opacity)
            || [
                surface.surface_x,
                surface.surface_y,
                surface.surface_width,
                surface.surface_height,
                surface.texture_source_x,
                surface.texture_source_y,
                surface.texture_source_width,
                surface.texture_source_height,
            ]
            .iter()
            .any(|value| !value.is_finite())
            || surface.surface_width <= 0.0
            || surface.surface_height <= 0.0
            || (surface.texture_id > 0
                && (surface.width == 0
                    || surface.height == 0
                    || surface.texture_source_width <= 0.0
                    || surface.texture_source_height <= 0.0))
            || (surface.parent_surface_id != 0
                && !window_surface_ids.contains(&surface.parent_surface_id))
            || (surface.popup_root_surface_id != 0
                && !window_surface_ids.contains(&surface.popup_root_surface_id))
        {
            return Err(WireError::Payload);
        }

        match surface.role {
            SurfaceRoleDescription::Root => {
                if surface.surface_id != window.surface_id
                    || surface.parent_surface_id != 0
                    || surface.popup_root_surface_id != 0
                {
                    return Err(WireError::Identity);
                }
            }
            SurfaceRoleDescription::Popup => {
                if surface.popup_root_surface_id != surface.surface_id {
                    return Err(WireError::Identity);
                }
            }
            SurfaceRoleDescription::Subsurface => {
                if surface.parent_surface_id == 0 {
                    return Err(WireError::Identity);
                }
            }
        }
    }
    Ok(())
}

fn valid_opacity(opacity: f32) -> bool {
    opacity.is_finite() && (0.0..=1.0).contains(&opacity)
}

fn validate_finished_message(builder: &FlatBufferBuilder<'_>) -> Result<(), WireError> {
    if builder.finished_data().len() > MAX_MESSAGE_BYTES {
        return Err(WireError::Size(builder.finished_data().len()));
    }
    Ok(())
}

fn monitor_id(id: OutputId) -> Option<i64> {
    i64::try_from(id.0).ok()
}

/// Resolves the configured system bar against the live topology. A configured
/// connector that is currently absent falls back to the ticker output so the
/// bar survives hotplug instead of disappearing with its monitor.
fn resolve_system_bar(
    snapshot: &TopologySnapshot,
    system_bar: &SystemBarOptions,
    ticker: i64,
) -> (Vec<i64>, fb::SystemBarSide, f64) {
    if system_bar.side == SystemBarSide::Hidden || system_bar.thickness <= 0.0 {
        return (Vec::new(), fb::SystemBarSide::Hidden, 0.0);
    }
    let mut configured = snapshot
        .outputs
        .iter()
        .filter(|output| system_bar.outputs.contains(&output.name))
        .filter_map(|output| monitor_id(output.id))
        .collect::<Vec<_>>();
    if configured.is_empty() && ticker >= 0 {
        configured.push(ticker);
    }
    let side = match system_bar.side {
        SystemBarSide::Left => fb::SystemBarSide::Left,
        SystemBarSide::Right => fb::SystemBarSide::Right,
        SystemBarSide::Top => fb::SystemBarSide::Top,
        SystemBarSide::Bottom => fb::SystemBarSide::Bottom,
        SystemBarSide::Hidden => unreachable!("hidden side returned above"),
    };
    (configured, side, system_bar.thickness)
}

#[cfg(test)]
#[path = "wire/tests.rs"]
mod tests;
