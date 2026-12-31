//! Compositor-owned text sessions and `zwp_text_input_v3`.
//!
//! Smithay's text-input and input-method helpers are intentionally coupled.
//! Denial's broker also serves Flutter editors, so this local state machine
//! lets the shell, Wayland clients, and an external engine meet at one
//! routing boundary.

use std::{
    mem,
    time::{Duration, Instant},
};

use smithay::input::Seat;
use smithay::reexports::wayland_protocols::wp::text_input::zv3::server::{
    zwp_text_input_manager_v3::{self, ZwpTextInputManagerV3},
    zwp_text_input_v3::{self, ChangeCause, ContentPurpose, ZwpTextInputV3},
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId, ObjectId};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::utils::Rectangle;
use tracing::debug;

use super::super::flutter_runtime::TextInputSnapshot;
use super::input_method::{EditorEndpoint, EditorSnapshot, InputMethodTransaction};
use super::{RuntimeState, WaylandFrontend};

const MANAGER_VERSION: u32 = 2;
const MAX_TEXT_INPUTS: usize = 1024;
const MAX_TEXT_INPUTS_PER_CLIENT: usize = 16;
const MAX_SURROUNDING_TEXT_BYTES: usize = 4000;
const TOUCH_AUTHORIZATION_WINDOW: Duration = Duration::from_millis(250);

#[path = "text_input/panel.rs"]
mod panel;

fn finite_i32(value: f64) -> i32 {
    value
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct CursorRectangle {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SurroundingText {
    text: String,
    cursor: u32,
    anchor: u32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub(crate) enum TextInputEnterAction {
    #[default]
    Default = 0,
    Newline = 1,
    Go = 2,
    Search = 3,
    Send = 4,
    Next = 5,
    Done = 6,
    Previous = 7,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct PendingState {
    enabled: Option<bool>,
    surrounding: Option<SurroundingText>,
    change_cause: Option<u32>,
    content_type: Option<(u32, u32)>,
    cursor_rectangle: Option<CursorRectangle>,
    available_actions: Option<Vec<u32>>,
    enter_action: Option<TextInputEnterAction>,
}

impl PendingState {
    fn reset_for_enablement(&mut self, enabled: bool) {
        *self = Self {
            enabled: Some(enabled),
            ..Self::default()
        };
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct EditorState {
    surrounding: Option<SurroundingText>,
    change_cause: u32,
    content_type: Option<(u32, u32)>,
    cursor_rectangle: Option<CursorRectangle>,
    committed_cursor_rectangle: Option<CursorRectangle>,
    available_actions: Vec<u32>,
    enter_action: TextInputEnterAction,
}

#[derive(Clone, Debug)]
struct Instance<I, C> {
    id: I,
    client: C,
    version: u32,
    serial: u32,
    entered: bool,
    pending: PendingState,
    current: EditorState,
    input_panel_visible_hint: Option<bool>,
    touch_dismissed: bool,
    touch_authorized: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Focus<S, C> {
    surface: S,
    client: C,
}

#[derive(Debug)]
struct FocusTransition<I> {
    left: Vec<I>,
    entered: Vec<I>,
}

impl<I> Default for FocusTransition<I> {
    fn default() -> Self {
        Self {
            left: Vec::new(),
            entered: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CommitEffect {
    Ignored,
    Activated,
    Updated,
    Deactivated,
}

/// The protocol rules without Wayland resources. Keeping identity generic
/// makes focus, ordering, serial, and destruction behavior cheap to test.
#[derive(Debug)]
struct SessionState<I, C, S> {
    instances: Vec<Instance<I, C>>,
    focus: Option<Focus<S, C>>,
    active: Option<I>,
    activation_serial: u64,
    had_selection: bool,
    selection_serial: u64,
}

impl<I, C, S> Default for SessionState<I, C, S> {
    fn default() -> Self {
        Self {
            instances: Vec::new(),
            focus: None,
            active: None,
            activation_serial: 0,
            had_selection: false,
            selection_serial: 0,
        }
    }
}

impl<I, C, S> SessionState<I, C, S>
where
    I: Clone + Eq,
    C: Clone + Eq,
    S: Clone + Eq,
{
    fn register(&mut self, id: I, client: C, version: u32) -> bool {
        let entered = self
            .focus
            .as_ref()
            .is_some_and(|focus| focus.client == client);
        self.instances.push(Instance {
            id,
            client,
            version,
            serial: 0,
            entered,
            pending: PendingState::default(),
            current: EditorState::default(),
            input_panel_visible_hint: None,
            touch_dismissed: true,
            touch_authorized: false,
        });
        entered
    }

    fn remove(&mut self, id: &I) -> bool {
        let was_active = self.active.as_ref() == Some(id);
        self.instances.retain(|instance| &instance.id != id);
        if was_active {
            self.active = None;
            self.had_selection = false;
        }
        was_active
    }

    fn set_focus(&mut self, focus: Option<Focus<S, C>>) -> FocusTransition<I> {
        if self.focus == focus {
            return FocusTransition::default();
        }

        self.active = None;
        self.had_selection = false;
        let mut transition = FocusTransition::default();
        for instance in &mut self.instances {
            if instance.entered {
                transition.left.push(instance.id.clone());
            }
            instance.entered = false;
            instance.pending = PendingState::default();
            instance.current = EditorState::default();
            instance.input_panel_visible_hint = None;
            instance.touch_dismissed = true;
            instance.touch_authorized = false;
        }

        self.focus = focus;
        let Some(focus) = self.focus.as_ref() else {
            return transition;
        };
        for instance in &mut self.instances {
            if instance.client == focus.client {
                instance.entered = true;
                transition.entered.push(instance.id.clone());
            }
        }
        transition
    }

    fn is_entered(&self, id: &I) -> bool {
        self.instances
            .iter()
            .find(|instance| &instance.id == id)
            .is_some_and(|instance| instance.entered)
    }

    fn request_enablement(&mut self, id: &I, enabled: bool) {
        if let Some(instance) = self
            .instances
            .iter_mut()
            .find(|instance| &instance.id == id && instance.entered)
        {
            instance.pending.reset_for_enablement(enabled);
        }
    }

    fn set_surrounding(&mut self, id: &I, surrounding: SurroundingText) {
        if let Some(instance) = self
            .instances
            .iter_mut()
            .find(|instance| &instance.id == id && instance.entered)
        {
            instance.pending.surrounding = Some(surrounding);
        }
    }

    fn set_change_cause(&mut self, id: &I, cause: u32) {
        if let Some(instance) = self
            .instances
            .iter_mut()
            .find(|instance| &instance.id == id && instance.entered)
        {
            instance.pending.change_cause = Some(cause);
        }
    }

    fn set_content_type(&mut self, id: &I, hint: u32, purpose: u32) {
        if let Some(instance) = self
            .instances
            .iter_mut()
            .find(|instance| &instance.id == id && instance.entered)
        {
            instance.pending.content_type = Some((hint, purpose));
        }
    }

    fn set_cursor_rectangle(&mut self, id: &I, rectangle: CursorRectangle) {
        if let Some(instance) = self
            .instances
            .iter_mut()
            .find(|instance| &instance.id == id && instance.entered)
        {
            instance.pending.cursor_rectangle = Some(rectangle);
        }
    }

    fn set_available_actions(&mut self, id: &I, actions: Vec<u32>) {
        if let Some(instance) = self
            .instances
            .iter_mut()
            .find(|instance| &instance.id == id && instance.entered)
        {
            instance.pending.available_actions = Some(actions);
        }
    }

    fn set_enter_action(&mut self, id: &I, action: TextInputEnterAction) {
        if let Some(instance) = self
            .instances
            .iter_mut()
            .find(|instance| &instance.id == id && instance.entered)
        {
            instance.pending.enter_action = Some(action);
        }
    }

    fn set_input_panel_hint(&mut self, id: &I, visible: bool) {
        if let Some(instance) = self
            .instances
            .iter_mut()
            .find(|instance| &instance.id == id && instance.entered)
        {
            if instance.input_panel_visible_hint != Some(visible) {
                instance.input_panel_visible_hint = Some(visible);
            }
            let touch_authorized = visible && instance.touch_authorized;
            if visible && touch_authorized {
                instance.touch_dismissed = false;
                if self.active.as_ref() == Some(id) {
                    instance.touch_authorized = false;
                    self.activation_serial = self.activation_serial.wrapping_add(1);
                }
            } else if !visible {
                instance.touch_authorized = false;
                instance.touch_dismissed = true;
            }
        }
    }

    /// Authorize an editor response on the currently entered surface.
    ///
    /// text-input-v3 carries no touch serial linking an editor commit to a
    /// gesture. A timeout cannot establish that link: asynchronous editors may
    /// respond later. Keep one pending authorization until editor engagement,
    /// focus loss, explicit panel dismissal, or an interaction with the shell.
    /// Clients remain responsible for declaring whether an editor is active.
    fn begin_touch_authorization(&mut self) -> bool {
        let mut has_protocol_endpoint = false;
        for instance in self
            .instances
            .iter_mut()
            .filter(|instance| instance.entered)
        {
            has_protocol_endpoint = true;
            instance.touch_authorized = true;
        }
        // A terminal (foot) enables its editor once, when it takes the
        // keyboard, takes keys anywhere on its surface and sends nothing on a
        // tap: the tap itself shows the panel.
        if let Some(active) = self.active.as_ref()
            && let Some(instance) = self.instances.iter_mut().find(|instance| {
                &instance.id == active
                    && instance.entered
                    && instance.current.content_type.is_some_and(|(_, purpose)| {
                        purpose == ContentPurpose::Terminal as u32
                    })
            })
        {
            instance.touch_authorized = false;
            instance.touch_dismissed = false;
            self.activation_serial = self.activation_serial.wrapping_add(1);
        }
        has_protocol_endpoint
    }

    fn dismiss_touch_authorization(&mut self) {
        for instance in &mut self.instances {
            instance.touch_authorized = false;
            instance.touch_dismissed = true;
        }
    }

    fn commit(&mut self, id: &I) -> CommitEffect {
        let Some(index) = self
            .instances
            .iter()
            .position(|instance| &instance.id == id)
        else {
            return CommitEffect::Ignored;
        };
        self.instances[index].serial = self.instances[index].serial.wrapping_add(1);
        if !self.instances[index].entered {
            return CommitEffect::Ignored;
        }

        let pending = mem::take(&mut self.instances[index].pending);
        let editor_engaged = pending.enabled == Some(true)
            || pending.surrounding.is_some()
            || pending.content_type.is_some()
            || pending.cursor_rectangle.is_some();
        match pending.enabled {
            Some(true) => {
                if self.active.as_ref().is_some_and(|active| active != id) {
                    return CommitEffect::Ignored;
                }
                let already_active = self.active.as_ref() == Some(id);
                let touch_authorized = mem::take(&mut self.instances[index].touch_authorized);
                let was_dismissed = self.instances[index].touch_dismissed;
                self.active = Some(id.clone());
                self.instances[index].current = EditorState::default();
                Self::apply_pending(&mut self.instances[index], pending);
                self.instances[index].touch_dismissed =
                    !touch_authorized && (!already_active || was_dismissed);
                if touch_authorized {
                    self.activation_serial = self.activation_serial.wrapping_add(1);
                }
                self.refresh_selection();
                CommitEffect::Activated
            }
            Some(false) => {
                if self.active.as_ref() == Some(id) {
                    self.active = None;
                    self.had_selection = false;
                    self.instances[index].current = EditorState::default();
                    self.instances[index].input_panel_visible_hint = None;
                    self.instances[index].touch_dismissed = true;
                    CommitEffect::Deactivated
                } else {
                    CommitEffect::Ignored
                }
            }
            None => {
                if self.active.as_ref() != Some(id) {
                    return CommitEffect::Ignored;
                }
                Self::apply_pending(&mut self.instances[index], pending);
                if editor_engaged && mem::take(&mut self.instances[index].touch_authorized) {
                    self.instances[index].touch_dismissed = false;
                    self.activation_serial = self.activation_serial.wrapping_add(1);
                }
                self.refresh_selection();
                CommitEffect::Updated
            }
        }
    }

    fn refresh_selection(&mut self) {
        let has_selection = self
            .active
            .as_ref()
            .and_then(|active| {
                self.instances
                    .iter()
                    .find(|instance| &instance.id == active && instance.entered)
            })
            .is_some_and(|instance| {
                let (hint, purpose) = instance.current.content_type.unwrap_or_default();
                has_non_sensitive_selection(
                    instance
                        .current
                        .surrounding
                        .as_ref()
                        .map(|s| (s.text.as_str(), s.cursor, s.anchor)),
                    hint,
                    purpose,
                )
            });
        if has_selection {
            if !self.had_selection {
                self.selection_serial = self.selection_serial.wrapping_add(1).max(1);
            }
            self.had_selection = true;
        } else {
            self.had_selection = false;
        }
    }

    fn apply_pending(instance: &mut Instance<I, C>, mut pending: PendingState) {
        if let Some(surrounding) = pending.surrounding.take() {
            instance.current.surrounding = Some(surrounding);
        }
        instance.current.change_cause = pending.change_cause.unwrap_or_default();
        if let Some(content_type) = pending.content_type {
            instance.current.content_type = Some(content_type);
        }
        if let Some(rectangle) = pending.cursor_rectangle {
            if instance.version >= 2 {
                instance.current.committed_cursor_rectangle = Some(rectangle);
            } else {
                instance.current.cursor_rectangle = Some(rectangle);
            }
        }
        if let Some(actions) = pending.available_actions {
            instance.current.available_actions = actions;
        }
        if let Some(enter_action) = pending.enter_action {
            instance.current.enter_action = enter_action;
        }
    }

    fn surface_committed(&mut self, surface: &S) {
        if self.focus.as_ref().map(|focus| &focus.surface) != Some(surface) {
            return;
        }
        let Some(active) = self.active.as_ref() else {
            return;
        };
        let Some(instance) = self
            .instances
            .iter_mut()
            .find(|instance| &instance.id == active)
        else {
            self.active = None;
            return;
        };
        if let Some(rectangle) = instance.current.committed_cursor_rectangle.take() {
            instance.current.cursor_rectangle = Some(rectangle);
        }
    }

    fn active_serial(&self) -> Option<(I, u32)> {
        let active = self.active.as_ref()?;
        self.instances
            .iter()
            .find(|instance| &instance.id == active && instance.entered)
            .map(|instance| (instance.id.clone(), instance.serial))
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum SeatFocusKind {
    #[default]
    None,
    Wayland,
    #[cfg_attr(not(feature = "xwayland"), allow(dead_code))]
    Xwayland,
}

#[derive(Clone, Debug, PartialEq)]
struct FlutterEditor {
    generation: u64,
    lifecycle: u64,
    revision: u64,
    client_id: i64,
    active: bool,
    input_panel_visible: bool,
    secure: bool,
    surrounding_text: Option<(String, u32, u32)>,
    content_hint: u32,
    content_purpose: u32,
    enter_action: TextInputEnterAction,
    cursor_rectangle: Option<CursorRectangle>,
}

#[derive(Debug, Default)]
struct TextSessionBroker {
    last_panel_dismissal: Option<u64>,
    seat_focus: SeatFocusKind,
    shell_capture: bool,
    flutter: Option<FlutterEditor>,
    legacy_touch_keyboard: bool,
    flutter_panel_authorized: bool,
    flutter_touch_authorization_deadline: Option<Instant>,
    activation_serial: u64,
    flutter_had_selection: bool,
    flutter_selection_serial: u64,
    flutter_selection_client_id: Option<i64>,
}

impl TextSessionBroker {
    fn take_panel_dismissal(&mut self, current: &SoftwareKeyboardState, serial: u64) -> bool {
        if !current.active
            || current.activation_serial != serial
            || self.shell_capture
            || self.last_panel_dismissal == Some(serial)
        {
            return false;
        }
        self.last_panel_dismissal = Some(serial);
        true
    }
    fn set_seat_focus(&mut self, focus: SeatFocusKind) {
        if self.seat_focus != focus {
            self.legacy_touch_keyboard = false;
        }
        self.seat_focus = focus;
    }

    fn set_shell_capture(&mut self, capture: bool) {
        self.shell_capture = capture;
    }

    fn note_client_touch(&mut self, protocol_available: bool) {
        self.legacy_touch_keyboard = !protocol_available
            && matches!(
                self.seat_focus,
                SeatFocusKind::Wayland | SeatFocusKind::Xwayland
            );
        // A protocol-aware touch is only permission for a future editor
        // response. Republishing the old visible state here would reopen a
        // manually closed panel even when this touch is unfocusing the field.
        if self.legacy_touch_keyboard {
            self.activation_serial = self.activation_serial.wrapping_add(1);
        }
    }

    fn note_flutter_touch(&mut self) {
        self.legacy_touch_keyboard = false;
        self.flutter_touch_authorization_deadline =
            Some(Instant::now() + TOUCH_AUTHORIZATION_WINDOW);
    }

    fn retire_flutter_generation(&mut self) {
        self.flutter = None;
        self.flutter_panel_authorized = false;
        self.flutter_touch_authorization_deadline = None;
        self.flutter_had_selection = false;
        self.flutter_selection_client_id = None;
    }

    fn observe_flutter_editor(&mut self, generation: u64, snapshot: TextInputSnapshot) -> bool {
        if self.flutter.as_ref().is_some_and(|current| {
            current.generation > generation
                || (current.generation == generation && current.revision >= snapshot.revision)
        }) {
            return false;
        }
        if self
            .flutter_touch_authorization_deadline
            .is_some_and(|deadline| Instant::now() > deadline)
        {
            self.flutter_touch_authorization_deadline = None;
        }
        if snapshot.active && snapshot.input_panel_visible {
            if self.flutter_touch_authorization_deadline.take().is_some() {
                self.flutter_panel_authorized = true;
                self.activation_serial = self.activation_serial.wrapping_add(1);
            }
        } else {
            self.flutter_panel_authorized = false;
        }
        let revision = snapshot.revision;
        let has_selection = snapshot.active
            && !snapshot.secure
            && has_non_sensitive_selection(
                snapshot
                    .surrounding_text
                    .as_deref()
                    .map(|text| (text, snapshot.cursor, snapshot.anchor)),
                snapshot.content_hint,
                snapshot.content_purpose,
            );
        if has_selection {
            if !self.flutter_had_selection
                || self.flutter_selection_client_id != Some(snapshot.client_id)
            {
                self.flutter_selection_serial =
                    self.flutter_selection_serial.wrapping_add(1).max(1);
            }
            self.flutter_had_selection = true;
            self.flutter_selection_client_id = Some(snapshot.client_id);
        } else {
            self.flutter_had_selection = false;
            self.flutter_selection_client_id = None;
        }
        self.flutter = Some(FlutterEditor {
            generation,
            lifecycle: snapshot.lifecycle_revision,
            revision,
            client_id: snapshot.client_id,
            active: snapshot.active,
            input_panel_visible: snapshot.input_panel_visible,
            secure: snapshot.secure,
            surrounding_text: snapshot
                .surrounding_text
                .map(|text| (text, snapshot.cursor, snapshot.anchor)),
            content_hint: snapshot.content_hint,
            content_purpose: snapshot.content_purpose,
            enter_action: snapshot.enter_action,
            cursor_rectangle: snapshot.cursor_rectangle.map(|rectangle| CursorRectangle {
                x: finite_i32(rectangle.x),
                y: finite_i32(rectangle.y),
                width: finite_i32(rectangle.width).max(0),
                height: finite_i32(rectangle.height).max(0),
            }),
        });
        true
    }
}

const MAX_BEFORE_CURSOR_BYTES: usize = 64;
const FLUTTER_SELECTION_SERIAL_TAG: u64 = 1 << 61;
const WAYLAND_SELECTION_SERIAL_TAG: u64 = 1 << 62;
const PRIMARY_SELECTION_SERIAL_TAG: u64 = 1 << 63;

fn is_sensitive_editor(content_hint: u32, content_purpose: u32) -> bool {
    let hints = zwp_text_input_v3::ContentHint::from_bits_truncate(content_hint);
    hints.intersects(
        zwp_text_input_v3::ContentHint::HiddenText
            | zwp_text_input_v3::ContentHint::SensitiveData,
    ) || content_purpose == ContentPurpose::Password as u32
}

fn non_sensitive_selection_slice(
    surrounding: Option<(&str, u32, u32)>,
    content_hint: u32,
    content_purpose: u32,
) -> Option<&str> {
    if is_sensitive_editor(content_hint, content_purpose) {
        return None;
    }
    let (text, cursor, anchor) = surrounding?;
    if cursor == anchor {
        return None;
    }
    let start = cursor.min(anchor) as usize;
    let end = cursor.max(anchor) as usize;
    if end > text.len() || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
        return None;
    }
    Some(&text[start..end])
}

fn has_non_sensitive_selection(
    surrounding: Option<(&str, u32, u32)>,
    content_hint: u32,
    content_purpose: u32,
) -> bool {
    non_sensitive_selection_slice(surrounding, content_hint, content_purpose).is_some()
}

fn before_cursor_tail(
    surrounding: Option<(&str, u32, u32)>,
    content_hint: u32,
    content_purpose: u32,
) -> (Option<String>, bool) {
    if is_sensitive_editor(content_hint, content_purpose) {
        return (None, false);
    }
    let Some((text, cursor, anchor)) = surrounding else {
        return (None, false);
    };
    let end = cursor.min(anchor) as usize;
    if end > text.len() || !text.is_char_boundary(end) {
        return (None, false);
    }
    if end <= MAX_BEFORE_CURSOR_BYTES {
        return (Some(text[..end].to_owned()), true);
    }
    let mut start = end - MAX_BEFORE_CURSOR_BYTES;
    while start < end && !text.is_char_boundary(start) {
        start += 1;
    }
    (Some(text[start..end].to_owned()), false)
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SoftwareKeyboardState {
    pub active: bool,
    pub input_panel_visible: bool,
    pub legacy: bool,
    pub content_hint: u32,
    pub content_purpose: u32,
    pub activation_serial: u64,
    /// An input method client composes the focused editor's text.
    pub input_method: bool,
    /// Up to 64 UTF-8 bytes immediately before the cursor when the editor
    /// reports surrounding text and is not hidden or sensitive.
    pub text_before_cursor: Option<String>,
    /// True when `text_before_cursor` begins at the start of the editor's
    /// reported surrounding text.
    pub text_before_cursor_at_start: bool,
    /// Visual and semantic role of the software keyboard's Enter key.
    pub enter_action: TextInputEnterAction,
    /// Non-zero while the focused editor or client exposes a non-sensitive
    /// text selection. Increments on each new selection.
    pub selection_serial: u64,
    /// True when the active selection belongs to an editable non-terminal field.
    pub selection_editable: bool,
    /// Optional `[x, y, width, height]` anchor rectangle in Flutter logical
    /// coordinates when a Wayland `text-input-v3` editor reports a cursor rect.
    pub selection_rect: Option<[i32; 4]>,
}

#[derive(Debug)]
pub(super) struct TextInputManager {
    _global: GlobalId,
    panels: panel::PanelFeedback,
    sessions: SessionState<ObjectId, ClientId, ObjectId>,
    resources: Vec<ZwpTextInputV3>,
    focus_surface: Option<WlSurface>,
    broker: TextSessionBroker,
}

impl TextInputManager {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        Self {
            panels: panel::PanelFeedback::new(display),
            _global: display
                .create_global::<RuntimeState, ZwpTextInputManagerV3, _>(MANAGER_VERSION, ()),
            sessions: SessionState::default(),
            resources: Vec::new(),
            focus_surface: None,
            broker: TextSessionBroker::default(),
        }
    }

    fn can_register(&self, client: &ClientId) -> bool {
        self.resources.len() < MAX_TEXT_INPUTS
            && self
                .sessions
                .instances
                .iter()
                .filter(|instance| &instance.client == client)
                .count()
                < MAX_TEXT_INPUTS_PER_CLIENT
    }

    fn register(&mut self, resource: ZwpTextInputV3, client: ClientId) {
        let entered = self
            .sessions
            .register(resource.id(), client, resource.version());
        if entered && let Some(surface) = self.focus_surface.as_ref() {
            resource.enter(surface);
        }
        self.resources.push(resource);
    }

    fn unregister(&mut self, id: &ObjectId) {
        self.sessions.remove(id);
        self.resources.retain(|resource| &resource.id() != id);
    }

    pub(super) fn set_keyboard_focus(
        &mut self,
        display: &DisplayHandle,
        surface: Option<WlSurface>,
        focus_kind: SeatFocusKind,
    ) {
        let surface_changed =
            self.focus_surface.as_ref().map(Resource::id) != surface.as_ref().map(Resource::id);
        self.broker.set_seat_focus(focus_kind);
        if !surface_changed {
            return;
        }
        self.broker.legacy_touch_keyboard = false;

        let old_surface = self.focus_surface.take();
        let left = self.sessions.set_focus(None).left;
        if let Some(old_surface) = old_surface.as_ref() {
            for id in left {
                if let Some(resource) = self.resource(&id) {
                    resource.leave(old_surface);
                }
            }
        }

        let Some(surface) = surface else {
            return;
        };
        let Ok(client) = display.get_client(surface.id()) else {
            debug!(surface_id = ?surface.id(), "text-input focus surface lost its client");
            return;
        };
        let transition = self.sessions.set_focus(Some(Focus {
            surface: surface.id(),
            client: client.id(),
        }));
        for id in transition.entered {
            if let Some(resource) = self.resource(&id) {
                resource.enter(&surface);
            }
        }
        self.focus_surface = Some(surface);
    }

    /// The client surface holding the seat's keyboard focus.
    pub(super) fn focus_surface(&self) -> Option<&WlSurface> {
        self.focus_surface.as_ref()
    }

    pub(super) fn surface_committed(&mut self, surface: &WlSurface) {
        self.sessions.surface_committed(&surface.id());
    }

    pub(super) fn set_shell_capture(&mut self, capture: bool) {
        if capture {
            self.sessions.dismiss_touch_authorization();
        }
        self.broker.set_shell_capture(capture);
    }

    pub(super) fn shell_captures_keyboard(&self) -> bool {
        self.broker.shell_capture
    }

    pub(super) fn targets_flutter(&self) -> bool {
        self.broker.shell_capture || self.broker.seat_focus == SeatFocusKind::None
    }

    pub(super) fn is_terminal_editor(&self) -> bool {
        let Some(active) = self.sessions.active.as_ref() else {
            return false;
        };
        self.sessions.instances.iter().any(|instance| {
            &instance.id == active
                && instance.entered
                && instance
                    .current
                    .content_type
                    .is_some_and(|(_, purpose)| purpose == ContentPurpose::Terminal as u32)
        })
    }

    /// Returns `(selected_text, possibly_truncated)` when the active Wayland
    /// `zwp_text_input_v3` editor reports a non-sensitive selection.
    pub(super) fn wayland_selected_text(&self) -> Option<(String, bool)> {
        if self.targets_flutter() || self.broker.seat_focus != SeatFocusKind::Wayland {
            return None;
        }
        let active = self.sessions.active.as_ref()?;
        let instance = self
            .sessions
            .instances
            .iter()
            .find(|instance| &instance.id == active && instance.entered)?;
        let (content_hint, content_purpose) = instance.current.content_type.unwrap_or_default();
        let surrounding = instance.current.surrounding.as_ref()?;
        let selected = non_sensitive_selection_slice(
            Some((surrounding.text.as_str(), surrounding.cursor, surrounding.anchor)),
            content_hint,
            content_purpose,
        )?;
        let possibly_truncated = surrounding.text.len() >= MAX_SURROUNDING_TEXT_BYTES - 64;
        Some((selected.to_owned(), possibly_truncated))
    }

    pub(super) fn observe_flutter_editor(&mut self, generation: u64, snapshot: TextInputSnapshot) {
        self.broker.observe_flutter_editor(generation, snapshot);
    }

    pub(super) fn retire_flutter_generation(&mut self) {
        self.broker.retire_flutter_generation();
    }

    /// Begin compositor software-keyboard policy for a client touch.
    ///
    /// Protocol-aware editors must publish fresh state after the touch to
    /// reopen. Clients with no text-input protocol endpoint use the focused
    /// seat fallback, which is required for terminals and Xwayland apps.
    pub(super) fn note_client_touch(&mut self) {
        let protocol_available = self.sessions.begin_touch_authorization();
        self.broker.note_client_touch(protocol_available);
    }

    /// A compositor-owned touch is outside the client editor boundary.
    pub(super) fn note_flutter_touch(&mut self) {
        self.sessions.dismiss_touch_authorization();
        self.broker.note_flutter_touch();
    }

    pub(super) fn software_keyboard_state(&self) -> SoftwareKeyboardState {
        if self.broker.shell_capture {
            return self.flutter_software_keyboard_state();
        }
        match self.broker.seat_focus {
            SeatFocusKind::Wayland => self.wayland_software_keyboard_state(),
            SeatFocusKind::Xwayland => self.legacy_software_keyboard_state(),
            SeatFocusKind::None => self.flutter_software_keyboard_state(),
        }
    }

    fn keyboard_activation_serial(&self) -> u64 {
        self.broker
            .activation_serial
            .wrapping_add(self.sessions.activation_serial)
    }

    pub(super) fn dismiss_panel(&mut self, activation_serial: u64) {
        let current = self.software_keyboard_state();
        if !self.broker.take_panel_dismissal(&current, activation_serial) {
            return;
        }
        if let Some((id, serial)) = self.sessions.active_serial() {
            self.panels.dismiss(&id, serial);
        }
        self.sessions.dismiss_touch_authorization();
        self.broker.legacy_touch_keyboard = false;
    }

    fn wayland_software_keyboard_state(&self) -> SoftwareKeyboardState {
        let Some(active) = self.sessions.active.as_ref() else {
            return self.legacy_software_keyboard_state();
        };
        let Some(instance) = self
            .sessions
            .instances
            .iter()
            .find(|instance| &instance.id == active && instance.entered)
        else {
            return self.legacy_software_keyboard_state();
        };
        let (content_hint, content_purpose) = instance.current.content_type.unwrap_or_default();
        let (text_before_cursor, text_before_cursor_at_start) = before_cursor_tail(
            instance
                .current
                .surrounding
                .as_ref()
                .map(|s| (s.text.as_str(), s.cursor, s.anchor)),
            content_hint,
            content_purpose,
        );
        let has_submit = instance.version >= 2
            && instance
                .current
                .available_actions
                .contains(&(zwp_text_input_v3::Action::Submit as u32));
        let enter_action = if instance.current.enter_action != TextInputEnterAction::Default {
            instance.current.enter_action
        } else if has_submit {
            if content_purpose == ContentPurpose::Url as u32 {
                TextInputEnterAction::Go
            } else {
                TextInputEnterAction::Done
            }
        } else if zwp_text_input_v3::ContentHint::from_bits_truncate(content_hint)
            .contains(zwp_text_input_v3::ContentHint::Multiline)
        {
            TextInputEnterAction::Newline
        } else {
            TextInputEnterAction::Default
        };
        let selection_serial = if self.sessions.had_selection {
            self.sessions.selection_serial | WAYLAND_SELECTION_SERIAL_TAG
        } else {
            0
        };
        SoftwareKeyboardState {
            active: true,
            input_panel_visible: instance.input_panel_visible_hint.unwrap_or(true)
                && !instance.touch_dismissed,
            legacy: false,
            content_hint,
            content_purpose,
            activation_serial: self.keyboard_activation_serial(),
            // The frontend, which owns the input method, fills it in.
            input_method: false,
            text_before_cursor,
            text_before_cursor_at_start,
            enter_action,
            selection_serial,
            selection_editable: selection_serial != 0
                && content_purpose != ContentPurpose::Terminal as u32,
            selection_rect: None,
        }
    }

    fn legacy_software_keyboard_state(&self) -> SoftwareKeyboardState {
        SoftwareKeyboardState {
            active: self.broker.legacy_touch_keyboard,
            input_panel_visible: self.broker.legacy_touch_keyboard,
            legacy: true,
            activation_serial: self.keyboard_activation_serial(),
            ..SoftwareKeyboardState::default()
        }
    }

    fn flutter_software_keyboard_state(&self) -> SoftwareKeyboardState {
        let Some(editor) = self.broker.flutter.as_ref().filter(|editor| editor.active) else {
            return SoftwareKeyboardState {
                activation_serial: self.keyboard_activation_serial(),
                ..SoftwareKeyboardState::default()
            };
        };
        let (text_before_cursor, text_before_cursor_at_start) = if editor.secure {
            (None, false)
        } else {
            before_cursor_tail(
                editor
                    .surrounding_text
                    .as_ref()
                    .map(|(text, cursor, anchor)| (text.as_str(), *cursor, *anchor)),
                editor.content_hint,
                editor.content_purpose,
            )
        };
        let selection_serial = if self.broker.flutter_had_selection {
            self.broker.flutter_selection_serial | FLUTTER_SELECTION_SERIAL_TAG
        } else {
            0
        };
        SoftwareKeyboardState {
            active: true,
            input_panel_visible: editor.input_panel_visible && self.broker.flutter_panel_authorized,
            legacy: false,
            content_hint: editor.content_hint,
            content_purpose: editor.content_purpose,
            activation_serial: self.keyboard_activation_serial(),
            input_method: false,
            text_before_cursor,
            text_before_cursor_at_start,
            enter_action: editor.enter_action,
            selection_serial,
            selection_editable: selection_serial != 0,
            selection_rect: None,
        }
    }

    /// Returns the focused Wayland `text-input-v3` surface and its committed
    /// non-empty cursor rectangle in logical surface-local coordinates.
    pub(super) fn wayland_cursor_rectangle(
        &self,
    ) -> Option<(WlSurface, Rectangle<i32, smithay::utils::Logical>)> {
        if self.targets_flutter() || self.broker.seat_focus != SeatFocusKind::Wayland {
            return None;
        }
        let surface = self.focus_surface.as_ref()?.clone();
        let active = self.sessions.active.as_ref()?;
        let instance = self
            .sessions
            .instances
            .iter()
            .find(|instance| &instance.id == active && instance.entered)?;
        let rect = instance.current.cursor_rectangle?;
        if rect.width < 0 || rect.height <= 0 {
            return None;
        }
        Some((
            surface,
            Rectangle::new((rect.x, rect.y).into(), (rect.width, rect.height).into()),
        ))
    }

    pub(super) fn input_method_snapshot(&self) -> Option<EditorSnapshot> {
        if self.broker.shell_capture {
            return self.flutter_input_method_snapshot();
        }
        match self.broker.seat_focus {
            SeatFocusKind::Wayland => self.wayland_input_method_snapshot(),
            SeatFocusKind::Xwayland => None,
            SeatFocusKind::None => self.flutter_input_method_snapshot(),
        }
    }

    fn wayland_input_method_snapshot(&self) -> Option<EditorSnapshot> {
        let (id, serial) = self.sessions.active_serial()?;
        let instance = self
            .sessions
            .instances
            .iter()
            .find(|instance| instance.id == id && instance.entered)?;
        let surface = self.focus_surface.as_ref()?.clone();
        let (content_hint, content_purpose) = instance.current.content_type.unwrap_or_default();
        Some(EditorSnapshot {
            endpoint: EditorEndpoint::Wayland {
                resource: id,
                serial,
                surface,
            },
            surrounding_text: instance.current.surrounding.as_ref().map(|surrounding| {
                (
                    surrounding.text.clone(),
                    surrounding.cursor,
                    surrounding.anchor,
                )
            }),
            change_cause: instance.current.change_cause,
            content_hint,
            content_purpose,
            cursor_rectangle: instance.current.cursor_rectangle.map(|rectangle| {
                Rectangle::new(
                    (rectangle.x, rectangle.y).into(),
                    (rectangle.width.max(0), rectangle.height.max(0)).into(),
                )
            }),
        })
    }

    fn flutter_input_method_snapshot(&self) -> Option<EditorSnapshot> {
        let editor = self
            .broker
            .flutter
            .as_ref()
            .filter(|editor| editor.active && !editor.secure)?;
        Some(EditorSnapshot {
            endpoint: EditorEndpoint::Flutter {
                generation: editor.generation,
                lifecycle: editor.lifecycle,
                client_id: editor.client_id,
            },
            surrounding_text: editor.surrounding_text.clone(),
            change_cause: 1,
            content_hint: editor.content_hint,
            content_purpose: editor.content_purpose,
            cursor_rectangle: editor.cursor_rectangle.map(|rectangle| {
                Rectangle::new(
                    (rectangle.x, rectangle.y).into(),
                    (rectangle.width, rectangle.height).into(),
                )
            }),
        })
    }

    #[allow(dead_code)]
    pub(super) fn delete_surrounding_text(&mut self, before: u32, after: u32) -> bool {
        let Some((id, serial)) = self.sessions.active_serial() else {
            return false;
        };
        let Some(resource) = self.resource(&id) else {
            self.sessions.remove(&id);
            return false;
        };
        resource.delete_surrounding_text(before, after);
        resource.done(serial);
        true
    }

    pub(super) fn invoke_submit_action(&mut self) -> Option<bool> {
        let (id, serial) = self.sessions.active_serial()?;
        let has_submit = self.sessions.instances.iter().any(|instance| {
            instance.id == id
                && instance.entered
                && instance.version >= 2
                && instance
                    .current
                    .available_actions
                    .contains(&(zwp_text_input_v3::Action::Submit as u32))
        });
        if !has_submit {
            return None;
        }
        let Some(resource) = self.resource(&id) else {
            self.sessions.remove(&id);
            return Some(false);
        };
        resource.action(zwp_text_input_v3::Action::Submit, serial);
        resource.done(serial);
        Some(true)
    }

    pub(super) fn apply_input_method(
        &mut self,
        id: &ObjectId,
        serial: u32,
        transaction: &InputMethodTransaction,
        serial_matches: bool,
    ) -> bool {
        if self.sessions.active_serial().as_ref() != Some(&(id.clone(), serial)) {
            return false;
        }
        let Some(resource) = self.resource(id).cloned() else {
            self.sessions.remove(id);
            return false;
        };
        if let Some((before, after)) = transaction.delete_surrounding {
            resource.delete_surrounding_text(before, after);
        }
        if let Some(text) = transaction.commit_string.as_ref() {
            resource.commit_string(Some(text.clone()));
        }
        if let Some((text, cursor_begin, cursor_end)) = transaction.preedit_string.as_ref() {
            resource.preedit_string(Some(text.clone()), *cursor_begin, *cursor_end);
        }
        resource.done(if serial_matches { serial } else { 0 });
        true
    }

    fn resource(&self, id: &ObjectId) -> Option<&ZwpTextInputV3> {
        self.resources
            .iter()
            .find(|resource| resource.id() == *id && resource.is_alive())
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct TextInputUserData {
    accepted: bool,
}

impl GlobalDispatch<ZwpTextInputManagerV3, ()> for RuntimeState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpTextInputManagerV3>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwpTextInputManagerV3, ()> for RuntimeState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &ZwpTextInputManagerV3,
        request: zwp_text_input_manager_v3::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwp_text_input_manager_v3::Request::GetTextInput { id, seat } => {
                let accepted = state.wayland.as_ref().is_some_and(|frontend| {
                    Seat::<RuntimeState>::from_resource(&seat)
                        .is_some_and(|seat| seat == frontend.seat)
                        && frontend.text_input.can_register(&client.id())
                });
                let resource = data_init.init(id, TextInputUserData { accepted });
                if accepted && let Some(frontend) = state.wayland.as_mut() {
                    frontend.text_input.register(resource, client.id());
                }
            }
            zwp_text_input_manager_v3::Request::Destroy => {}
            _ => unreachable!(),
        }
    }
}

impl Dispatch<ZwpTextInputV3, TextInputUserData> for RuntimeState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpTextInputV3,
        request: zwp_text_input_v3::Request,
        data: &TextInputUserData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if !data.accepted {
            return;
        }
        let Some(frontend) = state.wayland.as_mut() else {
            return;
        };
        let mut commit_effect = None;
        let sessions = &mut frontend.text_input.sessions;
        let id = resource.id();
        if !matches!(
            &request,
            zwp_text_input_v3::Request::Commit | zwp_text_input_v3::Request::Destroy
        ) && !sessions.is_entered(&id)
        {
            return;
        }
        match request {
            zwp_text_input_v3::Request::Enable => sessions.request_enablement(&id, true),
            zwp_text_input_v3::Request::Disable => sessions.request_enablement(&id, false),
            zwp_text_input_v3::Request::SetSurroundingText {
                text,
                cursor,
                anchor,
            } => {
                if let Some(surrounding) = valid_surrounding_text(text, cursor, anchor) {
                    sessions.set_surrounding(&id, surrounding);
                }
            }
            zwp_text_input_v3::Request::SetTextChangeCause { cause } => {
                let cause = cause.into_result().unwrap_or(ChangeCause::Other);
                sessions.set_change_cause(&id, cause as u32);
            }
            zwp_text_input_v3::Request::SetContentType { hint, purpose } => {
                let purpose = purpose.into_result().unwrap_or(ContentPurpose::Normal);
                sessions.set_content_type(&id, u32::from(hint), purpose as u32);
            }
            zwp_text_input_v3::Request::SetCursorRectangle {
                x,
                y,
                width,
                height,
            } => {
                let rectangle = super::app_scale::logical_rectangle(
                    client,
                    Rectangle::new((x, y).into(), (width, height).into()),
                );
                sessions.set_cursor_rectangle(
                    &id,
                    CursorRectangle {
                        x: rectangle.loc.x,
                        y: rectangle.loc.y,
                        width: rectangle.size.w,
                        height: rectangle.size.h,
                    },
                )
            }
            zwp_text_input_v3::Request::Commit => {
                let had_selection = sessions.had_selection;
                let effect = sessions.commit(&id);
                if matches!(effect, CommitEffect::Activated | CommitEffect::Updated) {
                    frontend.text_input.broker.legacy_touch_keyboard = false;
                }
                if had_selection && !frontend.text_input.sessions.had_selection {
                    frontend.primary_selection.suppress_overlay();
                }
                commit_effect = Some(effect);
            }
            zwp_text_input_v3::Request::SetAvailableActions { available_actions } => {
                match parse_available_actions(&available_actions) {
                    Some(actions) => sessions.set_available_actions(&id, actions),
                    None => resource.post_error(
                        zwp_text_input_v3::Error::InvalidAction,
                        "available actions contain none, duplicates, or malformed data",
                    ),
                }
            }
            zwp_text_input_v3::Request::ShowInputPanel => {
                sessions.set_input_panel_hint(&id, true);
            }
            zwp_text_input_v3::Request::HideInputPanel => {
                sessions.set_input_panel_hint(&id, false);
            }
            zwp_text_input_v3::Request::Destroy => {}
            _ => unreachable!(),
        }
        let input_method_changed = commit_effect.is_some_and(|effect| match effect {
            CommitEffect::Activated => frontend.synchronize_input_method_activation(&id),
            _ => frontend.synchronize_input_method(),
        });
        if input_method_changed {
            state.scene_sync.mark_dirty();
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwpTextInputV3,
        data: &TextInputUserData,
    ) {
        if data.accepted
            && let Some(frontend) = state.wayland.as_mut()
        {
            frontend.text_input.unregister(&resource.id());
            if frontend.synchronize_input_method() {
                state.scene_sync.mark_dirty();
            }
        }
    }
}

fn valid_surrounding_text(text: String, cursor: i32, anchor: i32) -> Option<SurroundingText> {
    if text.len() > MAX_SURROUNDING_TEXT_BYTES {
        return None;
    }
    let cursor = usize::try_from(cursor).ok()?;
    let anchor = usize::try_from(anchor).ok()?;
    if cursor > text.len()
        || anchor > text.len()
        || !text.is_char_boundary(cursor)
        || !text.is_char_boundary(anchor)
    {
        return None;
    }
    Some(SurroundingText {
        text,
        cursor: cursor as u32,
        anchor: anchor as u32,
    })
}

fn parse_available_actions(bytes: &[u8]) -> Option<Vec<u32>> {
    let (chunks, remainder) = bytes.as_chunks::<4>();
    if !remainder.is_empty() {
        return None;
    }
    let mut actions = Vec::with_capacity(bytes.len() / 4);
    for chunk in chunks {
        let action = u32::from_ne_bytes(*chunk);
        if action == 0 || actions.contains(&action) {
            return None;
        }
        actions.push(action);
    }
    Some(actions)
}

impl WaylandFrontend {
    pub(in super::super) fn shell_captures_keyboard(&self) -> bool {
        self.text_input.shell_captures_keyboard()
    }

    pub(super) fn synchronize_input_method(&mut self) -> bool {
        let snapshot = self.text_input.input_method_snapshot();
        self.input_method.synchronize(snapshot)
    }

    fn synchronize_input_method_activation(&mut self, resource: &ObjectId) -> bool {
        let snapshot = self.text_input.input_method_snapshot();
        let selected = snapshot.as_ref().is_some_and(|snapshot| {
            matches!(
                &snapshot.endpoint,
                EditorEndpoint::Wayland {
                    resource: selected,
                    ..
                } if selected == resource
            )
        });
        if selected {
            self.input_method.synchronize_activation(snapshot)
        } else {
            self.input_method.synchronize(snapshot)
        }
    }

    pub(crate) fn set_input_method_blocked(&mut self, blocked: bool) -> bool {
        self.input_method.set_blocked(blocked)
    }

    /// Commits shell-keyboard text to the focused editor the way an input
    /// method does, replacing `replaced` just before the cursor first. `None`
    /// when no editor speaks text-input; `Some(false)` when the editor's text
    /// shows the cursor is no longer after `replaced`.
    pub(crate) fn commit_shell_keyboard_text(
        &mut self,
        replaced: Option<&str>,
        text: &str,
    ) -> Option<bool> {
        let editor = self.text_input.input_method_snapshot()?;
        if let Some(replaced) = replaced {
            match (&editor.endpoint, &editor.surrounding_text) {
                // Wayland clients that never send surrounding text (such as
                // GPUI or basic text-input-v3 toolkits) often ignore
                // delete_surrounding_text while still applying commit_string,
                // duplicating the word. Fall back to BackSpace + retyping.
                (EditorEndpoint::Wayland { .. }, None) => return None,
                (_, Some((surrounding, cursor, anchor)))
                    if !replacement_fits(surrounding, *cursor, *anchor, replaced) =>
                {
                    return Some(false);
                }
                _ => {}
            }
        }
        let transaction = InputMethodTransaction {
            commit_string: (!text.is_empty()).then(|| text.to_owned()),
            preedit_string: None,
            delete_surrounding: replaced.map(|replaced| (replaced.len() as u32, 0)),
        };
        Some(match editor.endpoint {
            EditorEndpoint::Wayland {
                resource,
                serial,
                surface,
            } => {
                if transaction.writes() {
                    self.note_client_text(&surface);
                }
                self.text_input
                    .apply_input_method(&resource, serial, &transaction, true)
            }
            EditorEndpoint::Flutter {
                generation,
                client_id,
                ..
            } => {
                self.input_method
                    .queue_flutter_transaction(generation, client_id, transaction);
                true
            }
        })
    }

    /// Whether an external Wayland input method (such as Fcitx) currently
    /// composes the focused editor.
    pub(crate) fn serves_external_input_method(&self) -> bool {
        self.input_method.serves_editor()
    }

    /// Performs the focused editor's Enter action when it declares one, or
    /// commits a line break in a multi-line editor. Returns `None` when the
    /// key should travel as a normal `Return` keystroke instead.
    pub(crate) fn perform_shell_keyboard_enter(&mut self) -> Option<bool> {
        if self.input_method.serves_editor() {
            return None;
        }
        if !self.text_input.shell_captures_keyboard()
            && self.text_input.broker.seat_focus == SeatFocusKind::Wayland
            && let Some(delivered) = self.text_input.invoke_submit_action()
        {
            return Some(delivered);
        }
        if self.shell_keyboard_editor_multiline() {
            return self.commit_shell_keyboard_text(None, "\n");
        }
        None
    }

    /// Whether the focused editor takes several lines. The shell keyboard's
    /// Enter types a line break there, as an input method's does; elsewhere
    /// it is the Enter key, which may submit.
    pub(crate) fn shell_keyboard_editor_multiline(&self) -> bool {
        self.text_input
            .input_method_snapshot()
            .is_some_and(|editor| {
                zwp_text_input_v3::ContentHint::from_bits_truncate(editor.content_hint)
                    .contains(zwp_text_input_v3::ContentHint::Multiline)
            })
    }

    pub(crate) fn software_keyboard_state(&self) -> SoftwareKeyboardState {
        let input_method = self.input_method.serves_editor();
        let mut state = self.text_input.software_keyboard_state();
        state.input_method = input_method;
        if input_method {
            state.text_before_cursor = None;
            state.text_before_cursor_at_start = false;
            state.enter_action = TextInputEnterAction::Default;
        }
        if !self.text_input.targets_flutter() {
            let is_terminal = self.text_input.is_terminal_editor()
                || super::clipboard_io::is_focused_terminal(self);
            if state.selection_serial != 0 {
                state.selection_editable = !is_terminal;
            } else if let Some(primary_serial) = self.primary_selection.overlay_serial() {
                state.selection_serial = primary_serial | PRIMARY_SELECTION_SERIAL_TAG;
                state.selection_editable = state.active && !is_terminal;
            }
            if state.selection_serial != 0 {
                state.selection_rect = self.wayland_selection_rectangle_flutter();
            }
        }
        state
    }

    pub(crate) fn text_input_targets_flutter(&self) -> bool {
        self.text_input.targets_flutter()
    }

    pub(crate) fn clear_primary_selection_tracker(&mut self) {
        self.primary_selection.clear();
    }

    pub(crate) fn observe_flutter_text_editor(
        &mut self,
        generation: u64,
        snapshot: TextInputSnapshot,
    ) -> bool {
        self.text_input.observe_flutter_editor(generation, snapshot);
        self.synchronize_input_method()
    }

    pub(crate) fn drain_flutter_input_method_transactions(
        &mut self,
    ) -> impl Iterator<Item = (u64, i64, InputMethodTransaction)> + '_ {
        self.input_method.drain_flutter_transactions()
    }
}

/// The editor's last report may predate the newest keys, which reach it
/// before the replacement does: unless the text before the cursor already
/// ends with `replaced`, the word before the cursor only has to start it. An
/// empty word or a selection means the cursor moved.
fn replacement_fits(surrounding: &str, cursor: u32, anchor: u32, replaced: &str) -> bool {
    if cursor != anchor {
        return false;
    }
    let Some(before) = surrounding.get(..cursor as usize) else {
        return false;
    };
    let in_word = |character: char| character.is_alphanumeric() || character == '\'';
    // Only whole words: "lo" typed after an older "hel" is not replaceable,
    // while replacements that start with a separator (like " world" or " ")
    // already carry their own boundary.
    if let Some(rest) = before.strip_suffix(replaced) {
        return !replaced.chars().next().is_some_and(in_word)
            || !rest.chars().next_back().is_some_and(in_word);
    }
    let word_start = before
        .char_indices()
        .rev()
        .find(|&(_, character)| !in_word(character))
        .map_or(0, |(index, character)| index + character.len_utf8());
    let word = &before[word_start..];
    !word.is_empty() && replaced.starts_with(word)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_needs_the_word_before_the_cursor() {
        assert!(replacement_fits("so teh", 6, 6, "teh"));
        assert!(replacement_fits("so te", 5, 5, "teh"));
        assert!(replacement_fits("è perche", 9, 9, "perche"));
        assert!(replacement_fits("so the ", 7, 7, "the "));
        assert!(replacement_fits("so th", 5, 5, "the "));
        assert!(replacement_fits("hello world", 11, 11, " world"));
        assert!(replacement_fits("stain ", 6, 6, " "));
        assert!(!replacement_fits("so ", 3, 3, "teh"));
        assert!(!replacement_fits("hello", 5, 5, "teh"));
        assert!(!replacement_fits("so teh", 6, 3, "teh"));
        assert!(!replacement_fits("è", 1, 1, "e"));
        assert!(!replacement_fits("hello", 5, 5, "lo"));
    }

    #[test]
    fn before_cursor_tail_bounds_and_redacts_secrets() {
        assert_eq!(
            before_cursor_tail(Some(("starz?", 6, 6)), 0, 0),
            (Some("starz?".into()), true)
        );
        assert_eq!(
            before_cursor_tail(Some(("hello world", 5, 11)), 0, 0),
            (Some("hello".into()), true)
        );
        assert_eq!(
            before_cursor_tail(Some(("", 0, 0)), 0, 0),
            (Some(String::new()), true)
        );
        let long = "a".repeat(80);
        let (tail, at_start) = before_cursor_tail(Some((&long, 80, 80)), 0, 0);
        assert_eq!(tail.as_deref().map(str::len), Some(MAX_BEFORE_CURSOR_BYTES));
        assert!(!at_start);
        assert_eq!(
            before_cursor_tail(
                Some(("secret", 6, 6)),
                zwp_text_input_v3::ContentHint::HiddenText.bits(),
                0
            ),
            (None, false)
        );
        assert_eq!(
            before_cursor_tail(Some(("secret", 6, 6)), 0, ContentPurpose::Password as u32),
            (None, false)
        );
    }

    type Sessions = SessionState<u32, u32, u32>;

    fn focused() -> Sessions {
        let mut sessions = Sessions::default();
        sessions.register(1, 10, 1);
        sessions.set_focus(Some(Focus {
            surface: 100,
            client: 10,
        }));
        sessions
    }

    fn enable(sessions: &mut Sessions) {
        sessions.request_enablement(&1, true);
        assert_eq!(sessions.commit(&1), CommitEffect::Activated);
    }

    #[test]
    fn programmatic_editor_focus_does_not_open_panel() {
        let mut sessions = focused();
        enable(&mut sessions);
        assert!(sessions.instances[0].touch_dismissed);
    }

    #[test]
    fn manual_panel_feedback_is_current_once_and_survives_shell_touch_revocation() {
        let mut broker = TextSessionBroker::default();
        let current = SoftwareKeyboardState {
            active: true,
            input_panel_visible: false,
            activation_serial: 7,
            ..SoftwareKeyboardState::default()
        };
        assert!(!broker.take_panel_dismissal(&current, 6));
        // A shell drag revokes automatic showing before it finishes dismissing.
        assert!(broker.take_panel_dismissal(&current, 7));
        assert!(!broker.take_panel_dismissal(&current, 7));
        let next = SoftwareKeyboardState {
            activation_serial: 8,
            ..current
        };
        assert!(!broker.take_panel_dismissal(&next, 7));
        assert!(!broker.take_panel_dismissal(
            &SoftwareKeyboardState {
                active: false,
                ..next.clone()
            },
            8
        ));
        broker.shell_capture = true;
        assert!(!broker.take_panel_dismissal(&next, 8));
        broker.shell_capture = false;
        assert!(broker.take_panel_dismissal(&next, 8));
    }

    #[test]
    fn unfocus_touch_does_not_republish_stale_visible_state() {
        let mut sessions = focused();
        let mut broker = TextSessionBroker::default();
        broker.set_seat_focus(SeatFocusKind::Wayland);
        broker.note_client_touch(sessions.begin_touch_authorization());
        enable(&mut sessions);
        let serial = sessions.activation_serial + broker.activation_serial;
        assert_eq!(serial, 1);

        // The shell can close its panel without retiring the client's editor.
        // Until the asynchronous hide arrives, the old visible state remains.
        broker.note_client_touch(sessions.begin_touch_authorization());
        assert!(!sessions.instances[0].touch_dismissed);
        assert_eq!(
            sessions.activation_serial + broker.activation_serial,
            serial
        );
        sessions.commit(&1); // An empty response is not editor engagement.
        assert_eq!(
            sessions.activation_serial + broker.activation_serial,
            serial
        );
        sessions.request_enablement(&1, false);
        sessions.commit(&1);
        assert!(sessions.instances[0].touch_dismissed);
        assert_eq!(
            sessions.activation_serial + broker.activation_serial,
            serial
        );
    }

    #[test]
    fn editor_response_reopens_only_once_after_touch() {
        let mut sessions = focused();
        sessions.begin_touch_authorization();
        enable(&mut sessions);
        assert_eq!(sessions.activation_serial, 1);
        sessions.begin_touch_authorization();
        assert_eq!(sessions.activation_serial, 1);
        sessions.set_content_type(&1, 0, 0);
        sessions.commit(&1);
        assert_eq!(sessions.activation_serial, 2);
        sessions.set_content_type(&1, 0, 0);
        sessions.commit(&1);
        enable(&mut sessions);
        assert_eq!(sessions.activation_serial, 2);
    }

    #[test]
    fn explicit_show_counts_activation_when_it_consumes_touch() {
        let mut sessions = focused();
        sessions.begin_touch_authorization();
        sessions.set_input_panel_hint(&1, true);
        assert_eq!(sessions.activation_serial, 0);
        enable(&mut sessions);
        assert_eq!(sessions.activation_serial, 1);
        sessions.begin_touch_authorization();
        sessions.set_input_panel_hint(&1, true);
        assert_eq!(sessions.activation_serial, 2);
        sessions.set_input_panel_hint(&1, true);
        sessions.commit(&1);
        assert_eq!(sessions.activation_serial, 2);
    }

    #[test]
    fn a_tap_on_an_enabled_terminal_shows_the_panel() {
        let mut sessions = focused();
        sessions.request_enablement(&1, true);
        sessions.set_content_type(&1, 0, ContentPurpose::Terminal as u32);
        sessions.commit(&1);
        assert!(sessions.instances[0].touch_dismissed);
        let serial = sessions.activation_serial;
        assert!(sessions.begin_touch_authorization());
        assert!(!sessions.instances[0].touch_dismissed);
        assert_eq!(sessions.activation_serial, serial.wrapping_add(1));
    }

    #[test]
    fn a_tap_on_an_enabled_text_field_still_waits_for_the_editor() {
        let mut sessions = focused();
        sessions.request_enablement(&1, true);
        sessions.set_content_type(&1, 0, ContentPurpose::Normal as u32);
        sessions.commit(&1);
        let serial = sessions.activation_serial;
        assert!(sessions.begin_touch_authorization());
        assert!(sessions.instances[0].touch_dismissed);
        assert_eq!(sessions.activation_serial, serial);
    }

    #[test]
    fn legacy_touch_still_requests_keyboard_immediately() {
        for focus in [SeatFocusKind::Wayland, SeatFocusKind::Xwayland] {
            let mut broker = TextSessionBroker::default();
            broker.set_seat_focus(focus);
            broker.note_client_touch(false);
            assert!(broker.legacy_touch_keyboard);
            assert_eq!(broker.activation_serial, 1);
            broker.note_client_touch(false);
            assert_eq!(broker.activation_serial, 2);
        }
    }

    #[test]
    fn asynchronous_editor_response_survives_empty_commits() {
        let mut sessions = focused();
        assert!(sessions.begin_touch_authorization());
        // No wall clock participates; processing unrelated state cannot expire
        // the focused surface's pending editor response.
        for _ in 0..1024 {
            sessions.commit(&1);
        }
        assert!(sessions.instances[0].touch_authorized);
        enable(&mut sessions);
        assert!(!sessions.instances[0].touch_dismissed);
        assert!(!sessions.instances[0].touch_authorized);
    }

    #[test]
    fn repeated_enable_and_client_touches_do_not_flicker() {
        let mut sessions = focused();
        sessions.begin_touch_authorization();
        enable(&mut sessions);
        enable(&mut sessions);
        assert!(!sessions.instances[0].touch_dismissed);
        sessions.begin_touch_authorization();
        assert!(!sessions.instances[0].touch_dismissed);
        sessions.set_content_type(&1, 0, 0);
        sessions.commit(&1);
        assert!(!sessions.instances[0].touch_dismissed);
    }

    #[test]
    fn shell_touch_revokes_pending_and_visible_client_panel() {
        let mut sessions = focused();
        sessions.begin_touch_authorization();
        sessions.dismiss_touch_authorization();
        enable(&mut sessions);
        assert!(sessions.instances[0].touch_dismissed);
        sessions.begin_touch_authorization();
        enable(&mut sessions);
        sessions.dismiss_touch_authorization();
        enable(&mut sessions);
        assert!(sessions.instances[0].touch_dismissed);
    }

    #[test]
    fn focus_change_revokes_grant_even_within_the_same_client() {
        let mut sessions = focused();
        sessions.begin_touch_authorization();
        sessions.set_focus(Some(Focus {
            surface: 101,
            client: 10,
        }));
        enable(&mut sessions);
        assert!(sessions.instances[0].touch_dismissed);
        sessions.begin_touch_authorization();
        sessions.set_focus(None);
        sessions.set_focus(Some(Focus {
            surface: 100,
            client: 10,
        }));
        enable(&mut sessions);
        assert!(sessions.instances[0].touch_dismissed);
    }

    #[test]
    fn shell_focus_transfer_requires_a_fresh_client_activation() {
        let mut sessions = focused();
        enable(&mut sessions);
        assert_eq!(sessions.active, Some(1));

        let transition = sessions.set_focus(None);
        assert_eq!(transition.left, vec![1]);
        assert_eq!(sessions.active, None);

        let transition = sessions.set_focus(Some(Focus {
            surface: 100,
            client: 10,
        }));
        assert_eq!(transition.entered, vec![1]);
        assert_eq!(sessions.active, None);
        assert_eq!(sessions.commit(&1), CommitEffect::Ignored);

        enable(&mut sessions);
        assert_eq!(sessions.active, Some(1));
    }

    #[test]
    fn switching_editors_can_disable_then_enable_after_the_same_touch() {
        let mut sessions = focused();
        sessions.begin_touch_authorization();
        enable(&mut sessions);
        sessions.begin_touch_authorization();
        sessions.request_enablement(&1, false);
        sessions.commit(&1);
        assert!(sessions.instances[0].touch_dismissed);
        enable(&mut sessions);
        assert!(!sessions.instances[0].touch_dismissed);
    }

    #[test]
    fn explicit_hide_prevents_reopening_until_another_touch() {
        let mut sessions = focused();
        sessions.begin_touch_authorization();
        enable(&mut sessions);
        sessions.set_input_panel_hint(&1, false);
        sessions.set_input_panel_hint(&1, true);
        enable(&mut sessions);
        assert!(sessions.instances[0].touch_dismissed);
        sessions.begin_touch_authorization();
        sessions.set_input_panel_hint(&1, true);
        sessions.commit(&1);
        assert!(!sessions.instances[0].touch_dismissed);
    }

    #[test]
    fn panel_show_before_enable_preserves_authorization() {
        let mut sessions = focused();
        sessions.begin_touch_authorization();
        sessions.set_input_panel_hint(&1, true);
        enable(&mut sessions);
        assert!(!sessions.instances[0].touch_dismissed);
    }

    #[test]
    fn enter_action_commits_double_buffered_and_resets_on_reenable() {
        let mut sessions = focused();
        sessions.request_enablement(&1, true);
        sessions.set_enter_action(&1, TextInputEnterAction::Search);
        assert_eq!(sessions.instances[0].current.enter_action, TextInputEnterAction::Default);
        assert_eq!(sessions.commit(&1), CommitEffect::Activated);
        assert_eq!(sessions.instances[0].current.enter_action, TextInputEnterAction::Search);

        sessions.set_enter_action(&1, TextInputEnterAction::Newline);
        assert_eq!(sessions.commit(&1), CommitEffect::Updated);
        assert_eq!(sessions.instances[0].current.enter_action, TextInputEnterAction::Newline);

        enable(&mut sessions);
        assert_eq!(sessions.instances[0].current.enter_action, TextInputEnterAction::Default);
    }

    #[test]
    fn selection_serial_advances_once_per_selection_and_skips_passwords() {
        let mut sessions = focused();
        enable(&mut sessions);
        assert!(!sessions.had_selection);
        assert_eq!(sessions.selection_serial, 0);

        sessions.set_surrounding(
            &1,
            SurroundingText {
                text: "hello world".to_owned(),
                cursor: 5,
                anchor: 0,
            },
        );
        sessions.commit(&1);
        assert!(sessions.had_selection);
        assert_eq!(sessions.selection_serial, 1);

        // Adjusting a selection handle keeps the same serial without re-triggering.
        sessions.set_surrounding(
            &1,
            SurroundingText {
                text: "hello world".to_owned(),
                cursor: 11,
                anchor: 0,
            },
        );
        sessions.commit(&1);
        assert!(sessions.had_selection);
        assert_eq!(sessions.selection_serial, 1);

        // Collapsing the selection clears had_selection; a new selection gets serial 2.
        sessions.set_surrounding(
            &1,
            SurroundingText {
                text: "hello world".to_owned(),
                cursor: 11,
                anchor: 11,
            },
        );
        sessions.commit(&1);
        assert!(!sessions.had_selection);

        sessions.set_surrounding(
            &1,
            SurroundingText {
                text: "hello world".to_owned(),
                cursor: 6,
                anchor: 11,
            },
        );
        sessions.commit(&1);
        assert!(sessions.had_selection);
        assert_eq!(sessions.selection_serial, 2);

        // Password fields never expose a selection.
        sessions.set_content_type(&1, 0, ContentPurpose::Password as u32);
        sessions.commit(&1);
        assert!(!sessions.had_selection);
    }
}
