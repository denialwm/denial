//! External input methods and `zwp_input_method_v2`.
//!
//! Smithay's helper intentionally couples this protocol to Smithay's own
//! text-input implementation. Denial has a compositor-owned broker with both
//! Wayland and Flutter endpoints, so this adapter keeps the protocol state
//! local and feeds committed transactions through that broker.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use smithay::backend::input::{InputTime, KeyState, Keycode};
use smithay::input::Seat;
use smithay::input::keyboard::{
    FilterResult, KeyboardHandle, KeyboardSource, KeyboardTarget, KeymapFile, KeysymHandle,
    ModifiersState, SerializedMods, xkb,
};
use smithay::reexports::wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::{
    ChangeCause, ContentHint, ContentPurpose,
};
use smithay::reexports::wayland_protocols_misc::zwp_input_method_v2::server::{
    zwp_input_method_keyboard_grab_v2::{self, ZwpInputMethodKeyboardGrabV2},
    zwp_input_method_manager_v2::{self, ZwpInputMethodManagerV2},
    zwp_input_method_v2::{self, ZwpInputMethodV2},
    zwp_input_popup_surface_v2::{self, ZwpInputPopupSurfaceV2},
};
use smithay::reexports::wayland_protocols_misc::zwp_virtual_keyboard_v1::server::{
    zwp_virtual_keyboard_manager_v1::{self, ZwpVirtualKeyboardManagerV1},
    zwp_virtual_keyboard_v1::{self, ZwpVirtualKeyboardV1},
};
use smithay::reexports::wayland_server::backend::{ClientId, GlobalId, ObjectId};
use smithay::reexports::wayland_server::protocol::{
    wl_keyboard::KeymapFormat, wl_surface::WlSurface,
};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::utils::{Logical, Rectangle, SERIAL_COUNTER, Serial};
use smithay::wayland::compositor::{get_role, give_role};
use smithay::wayland::input_method::INPUT_POPUP_SURFACE_ROLE;
use tracing::{debug, info, warn};

use super::{RuntimeState, security_context};

const MANAGER_VERSION: u32 = 1;
const MAX_INPUT_METHOD_TEXT_BYTES: usize = 4000;
const MAX_INPUT_METHOD_POPUPS: usize = 8;
const MAX_VIRTUAL_KEYBOARDS: usize = 4;
const MAX_VIRTUAL_KEYMAP_BYTES: u32 = 1_048_576;
const MAX_VIRTUAL_KEYCODE: u32 = 0x2ff;
const XKB_KEYCODE_OFFSET: u32 = 8;
const PASSWORD_PURPOSE: u32 = 8;
const PIN_PURPOSE: u32 = 9;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct InputMethodTransaction {
    pub commit_string: Option<String>,
    pub preedit_string: Option<(String, i32, i32)>,
    pub delete_surrounding: Option<(u32, u32)>,
}

impl InputMethodTransaction {
    /// Whether it puts text in the editor, as typing does.
    pub(super) fn writes(&self) -> bool {
        self.commit_string.is_some()
            || self
                .preedit_string
                .as_ref()
                .is_some_and(|(text, ..)| !text.is_empty())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum EditorEndpoint {
    Wayland {
        resource: ObjectId,
        serial: u32,
        surface: WlSurface,
    },
    Flutter {
        generation: u64,
        lifecycle: u64,
        client_id: i64,
    },
}

impl EditorEndpoint {
    fn same_editor(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Wayland { resource: left, .. },
                Self::Wayland {
                    resource: right, ..
                },
            ) => left == right,
            (
                Self::Flutter {
                    generation: left_generation,
                    lifecycle: left_lifecycle,
                    client_id: left_client,
                },
                Self::Flutter {
                    generation: right_generation,
                    lifecycle: right_lifecycle,
                    client_id: right_client,
                },
            ) => {
                left_generation == right_generation
                    && left_lifecycle == right_lifecycle
                    && left_client == right_client
            }
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct EditorSnapshot {
    pub endpoint: EditorEndpoint,
    pub surrounding_text: Option<(String, u32, u32)>,
    pub change_cause: u32,
    pub content_hint: u32,
    pub content_purpose: u32,
    pub cursor_rectangle: Option<Rectangle<i32, Logical>>,
}

impl EditorSnapshot {
    fn permits_external_input_method(&self) -> bool {
        !matches!(self.content_purpose, PASSWORD_PURPOSE | PIN_PURPOSE)
    }
}

#[derive(Debug)]
struct InputMethodInstance {
    resource: ZwpInputMethodV2,
    client: ClientId,
    serial: u32,
    active: bool,
    active_endpoint: Option<EditorEndpoint>,
    pending: InputMethodTransaction,
}

#[derive(Clone, Debug)]
pub(super) struct InputMethodPopup {
    role: ZwpInputPopupSurfaceV2,
    surface: WlSurface,
}

impl InputMethodPopup {
    pub(super) fn surface(&self) -> &WlSurface {
        &self.surface
    }

    fn alive(&self) -> bool {
        self.role.is_alive() && self.surface.is_alive()
    }
}

#[derive(Debug)]
struct KeyboardRouteState<R = ZwpInputMethodKeyboardGrabV2> {
    resource: Option<R>,
    editor_active: bool,
    input_method_keys: HashSet<u32>,
}

impl<R> Default for KeyboardRouteState<R> {
    fn default() -> Self {
        Self {
            resource: None,
            editor_active: false,
            input_method_keys: HashSet::new(),
        }
    }
}

impl<R: PartialEq> KeyboardRouteState<R> {
    fn install_resource(&mut self, resource: R) {
        self.resource = Some(resource);
    }

    fn remove_resource(&mut self, resource: &R) {
        if self.resource.as_ref() == Some(resource) {
            self.resource = None;
        }
    }
}

/// Routes seat keys to the input method's keyboard grab.
///
/// The route is consulted before Smithay's keyboard grab instead of occupying
/// it: the seat has a single grab slot, and an XDG popup grab must be able to
/// take it while an editor keeps its input method active.
#[derive(Clone, Debug, Default)]
struct InputMethodKeyboardRoute {
    inner: Arc<Mutex<KeyboardRouteState>>,
}

impl InputMethodKeyboardRoute {
    fn install(&self, resource: ZwpInputMethodKeyboardGrabV2) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.install_resource(resource);
    }

    fn remove(&self, resource: &ZwpInputMethodKeyboardGrabV2) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Editor activation and keyboard-grab resource lifetimes are
        // independent. Fcitx replaces its grab after every activate event;
        // clearing activation while the old resource is destroyed would
        // leave the replacement grab installed but permanently bypassed.
        inner.remove_resource(resource);
    }

    fn set_active(&self, active: bool) {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .editor_active = active;
    }

    fn resource(&self) -> Option<ZwpInputMethodKeyboardGrabV2> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .resource
            .clone()
            .filter(Resource::is_alive)
    }

    /// Deliver a key transition to the input method when it owns the key.
    ///
    /// Presses reach the input method only while an editor is active; each
    /// release follows its press even after the editor deactivates. Fcitx
    /// destroys its grab on deactivation: a release that finds no grab goes
    /// to the seat focus, which otherwise keeps the modifier held.
    /// Without `sends_key` the input method learns the modifiers alone.
    fn intercept(
        &self,
        keycode: Keycode,
        state: KeyState,
        modifiers: Option<ModifiersState>,
        serial: Serial,
        time: InputTime,
        sends_key: bool,
    ) -> bool {
        let raw = keycode.raw().saturating_sub(XKB_KEYCODE_OFFSET);
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let resource = inner.resource.clone().filter(Resource::is_alive);
        let route_to_input_method = match state {
            KeyState::Pressed if inner.editor_active && resource.is_some() => {
                inner.input_method_keys.insert(raw);
                true
            }
            KeyState::Released => inner.input_method_keys.remove(&raw) && resource.is_some(),
            KeyState::Pressed => false,
        };
        if !route_to_input_method {
            return false;
        }
        if let Some(resource) = resource {
            if sends_key {
                resource.key(serial.into(), time.millis(), raw, state.into());
            }
            if let Some(modifiers) = modifiers {
                send_grab_modifiers(&resource, modifiers, serial);
            }
        }
        true
    }
}

fn send_grab_modifiers(
    resource: &ZwpInputMethodKeyboardGrabV2,
    modifiers: ModifiersState,
    serial: Serial,
) {
    let serialized = modifiers.serialized;
    resource.modifiers(
        serial.into(),
        serialized.depressed,
        serialized.latched,
        serialized.locked,
        serialized.layout_effective,
    );
}

/// Process a seat key transition like [`KeyboardHandle::input`], offering it
/// to the input method before Smithay's keyboard grab and focus.
pub(super) fn input_key<F>(
    state: &mut RuntimeState,
    keyboard: &KeyboardHandle<RuntimeState>,
    keycode: Keycode,
    key_state: KeyState,
    serial: Serial,
    time: InputTime,
    filter: F,
) where
    F: FnOnce(&mut RuntimeState, &ModifiersState, KeysymHandle<'_>) -> FilterResult<()>,
{
    // None: another source already holds or released this key.
    let Some((filter_result, mods_changed)) =
        keyboard.input_intercept(KeyboardSource::MAIN, state, keycode, key_state, filter)
    else {
        return;
    };
    if matches!(filter_result, FilterResult::Intercept(())) {
        return;
    }
    forward_key(
        state,
        keyboard,
        keycode,
        key_state,
        serial,
        time,
        mods_changed,
    );
}

/// Forward a key transition whose XKB state is already applied, offering it
/// to the input method before Smithay's keyboard grab and focus.
pub(super) fn forward_key(
    state: &mut RuntimeState,
    keyboard: &KeyboardHandle<RuntimeState>,
    keycode: Keycode,
    key_state: KeyState,
    serial: Serial,
    time: InputTime,
    mods_changed: bool,
) {
    let modifiers = mods_changed.then(|| keyboard.modifier_state());
    if state.wayland.as_ref().is_some_and(|frontend| {
        frontend
            .input_method
            .keyboard_route
            .intercept(keycode, key_state, modifiers, serial, time, true)
    }) {
        return;
    }
    keyboard.input_forward(state, keycode, key_state, serial, time, mods_changed);
}

/// Process the Shift the shell keyboard holds for the keys and taps after it.
///
/// The input method hands its modifiers on to the editor but never gets the
/// key: a Shift on its own switches input methods. `past_input_method` is for
/// one that gets the shell keyboard's keys, with their modifiers, another way.
pub(super) fn input_shell_shift(
    state: &mut RuntimeState,
    keyboard: &KeyboardHandle<RuntimeState>,
    keycode: Keycode,
    key_state: KeyState,
    time: InputTime,
    past_input_method: bool,
) {
    let Some(((), mods_changed)) = keyboard.input_intercept(
        KeyboardSource::MAIN,
        state,
        keycode,
        key_state,
        |_, _, _| (),
    ) else {
        return;
    };
    let serial = SERIAL_COUNTER.next_serial();
    let modifiers = keyboard.modifier_state();
    if let Some(frontend) = state.wayland.as_ref() {
        let route = &frontend.input_method.keyboard_route;
        let changed = mods_changed.then_some(modifiers);
        if !past_input_method && route.intercept(keycode, key_state, changed, serial, time, false) {
            return;
        }
        // A grab that began while Shift was down was told so.
        if key_state == KeyState::Released
            && let Some(resource) = route.resource()
        {
            send_grab_modifiers(&resource, modifiers, serial);
        }
    }
    keyboard.input_forward(state, keycode, key_state, serial, time, mods_changed);
}

fn forward_virtual_key(
    keyboard: &KeyboardHandle<RuntimeState>,
    state: &mut RuntimeState,
    keycode: u32,
    key_state: KeyState,
    time: InputTime,
) {
    // The physical event has already updated the seat's XKB state before the
    // input method received it. Forwarding here deliberately bypasses both
    // that update and input-method routing, preventing an IM -> virtual
    // keyboard -> IM loop while preserving the original modifier state.
    keyboard.input_forward(
        state,
        Keycode::new(keycode + XKB_KEYCODE_OFFSET),
        key_state,
        SERIAL_COUNTER.next_serial(),
        time,
        false,
    );
}

#[derive(Debug)]
pub(super) struct InputMethodManager {
    _input_method_global: GlobalId,
    _virtual_keyboard_global: GlobalId,
    instance: Option<InputMethodInstance>,
    editor: Option<EditorSnapshot>,
    blocked: bool,
    popups: Vec<InputMethodPopup>,
    keyboard_route: InputMethodKeyboardRoute,
    virtual_keyboards: Vec<ZwpVirtualKeyboardV1>,
    flutter_transactions: VecDeque<(u64, i64, InputMethodTransaction)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EditorPublication {
    Update,
    Activation,
}

impl EditorPublication {
    fn sends_activate(self, already_active: bool) -> bool {
        !already_active || self == Self::Activation
    }
}

impl InputMethodManager {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        Self {
            _input_method_global: display
                .create_global::<RuntimeState, ZwpInputMethodManagerV2, _>(MANAGER_VERSION, ()),
            _virtual_keyboard_global: display
                .create_global::<RuntimeState, ZwpVirtualKeyboardManagerV1, _>(MANAGER_VERSION, ()),
            instance: None,
            editor: None,
            blocked: false,
            popups: Vec::new(),
            keyboard_route: InputMethodKeyboardRoute::default(),
            virtual_keyboards: Vec::new(),
            flutter_transactions: VecDeque::new(),
        }
    }

    pub(super) fn set_blocked(&mut self, blocked: bool) -> bool {
        if self.blocked == blocked {
            return false;
        }
        self.blocked = blocked;
        self.publish_editor_state(EditorPublication::Update)
    }

    pub(super) fn synchronize(&mut self, editor: Option<EditorSnapshot>) -> bool {
        if self.editor == editor {
            return false;
        }
        self.editor = editor;
        self.publish_editor_state(EditorPublication::Update)
    }

    /// Publish a committed text-input enable, including when the selected
    /// editor resource was already active.
    pub(super) fn synchronize_activation(&mut self, editor: Option<EditorSnapshot>) -> bool {
        self.editor = editor;
        self.publish_editor_state(EditorPublication::Activation)
    }

    fn publish_editor_state(&mut self, publication: EditorPublication) -> bool {
        let effective = self
            .editor
            .as_ref()
            .filter(|editor| !self.blocked && editor.permits_external_input_method())
            .cloned();
        let Some(instance) = self
            .instance
            .as_mut()
            .filter(|instance| instance.resource.is_alive())
        else {
            self.keyboard_route.set_active(false);
            return false;
        };
        let same_editor = match (
            instance.active,
            effective.as_ref(),
            instance.active_endpoint.as_ref(),
        ) {
            (true, Some(next), Some(current)) => next.endpoint.same_editor(current),
            _ => false,
        };
        if instance.active && (!same_editor || effective.is_none()) {
            instance.resource.deactivate();
            instance.resource.done();
            instance.serial = instance.serial.wrapping_add(1);
            instance.active = false;
            instance.active_endpoint = None;
            instance.pending = InputMethodTransaction::default();
        }
        if let Some(editor) = effective {
            if publication.sends_activate(instance.active) {
                instance.resource.activate();
                instance.active = true;
                // input-method-v2 defines `activate` as a reset boundary for
                // requests staged against the preceding editor state.
                instance.pending = InputMethodTransaction::default();
            }
            // `same_editor` deliberately ignores mutable routing metadata such
            // as a Wayland text-input commit serial. Keep the identity stable,
            // but always retain the newest endpoint snapshot so transactions
            // are delivered with the serial the editor currently expects.
            instance.active_endpoint = Some(editor.endpoint.clone());
            if let Some((text, cursor, anchor)) = editor.surrounding_text {
                instance.resource.surrounding_text(text, cursor, anchor);
            }
            instance
                .resource
                .text_change_cause(change_cause(editor.change_cause));
            instance.resource.content_type(
                ContentHint::from_bits_truncate(editor.content_hint),
                content_purpose(editor.content_purpose),
            );
            let rectangle = editor.cursor_rectangle.unwrap_or_default();
            for popup in self.popups.iter().filter(|popup| popup.alive()) {
                popup.role.text_input_rectangle(
                    rectangle.loc.x,
                    rectangle.loc.y,
                    rectangle.size.w,
                    rectangle.size.h,
                );
            }
            instance.resource.done();
            instance.serial = instance.serial.wrapping_add(1);
        }
        self.keyboard_route.set_active(instance.active);
        self.popups.retain(InputMethodPopup::alive);
        true
    }

    fn can_register(&self) -> bool {
        // input-method-v2 permits one live input-method object per seat. Its
        // client owns the role until that object is destroyed or disconnects.
        self.instance
            .as_ref()
            .is_none_or(|instance| !instance.resource.is_alive())
    }

    fn register(&mut self, resource: ZwpInputMethodV2, client: ClientId) {
        debug_assert!(
            self.instance
                .as_ref()
                .is_none_or(|instance| !instance.resource.is_alive())
        );
        self.popups.clear();
        self.flutter_transactions.clear();
        self.instance = Some(InputMethodInstance {
            resource,
            client,
            serial: 0,
            active: false,
            active_endpoint: None,
            pending: InputMethodTransaction::default(),
        });
        self.publish_editor_state(EditorPublication::Update);
        info!("Wayland input method connected");
    }

    fn unregister(&mut self, resource: &ZwpInputMethodV2) -> bool {
        if self
            .instance
            .as_ref()
            .is_none_or(|instance| instance.resource != *resource)
        {
            return false;
        }
        self.instance = None;
        self.popups.clear();
        self.flutter_transactions.clear();
        self.virtual_keyboards.clear();
        self.keyboard_route.set_active(false);
        info!("Wayland input method disconnected");
        true
    }

    fn accepts(&self, resource: &ZwpInputMethodV2) -> bool {
        self.instance
            .as_ref()
            .is_some_and(|instance| instance.resource == *resource && resource.is_alive())
    }

    fn can_register_virtual_keyboard(&self, client: &ClientId) -> bool {
        self.virtual_keyboards
            .iter()
            .filter(|resource| resource.is_alive())
            .count()
            < MAX_VIRTUAL_KEYBOARDS
            && self
                .instance
                .as_ref()
                .is_some_and(|instance| instance.resource.is_alive() && &instance.client == client)
    }

    fn register_virtual_keyboard(&mut self, resource: ZwpVirtualKeyboardV1) {
        self.virtual_keyboards.retain(Resource::is_alive);
        self.virtual_keyboards.push(resource);
    }

    fn unregister_virtual_keyboard(&mut self, resource: &ZwpVirtualKeyboardV1) {
        self.virtual_keyboards
            .retain(|candidate| candidate != resource && candidate.is_alive());
    }

    fn accepts_virtual_keyboard(&self, resource: &ZwpVirtualKeyboardV1) -> bool {
        resource.is_alive()
            && self
                .virtual_keyboards
                .iter()
                .any(|candidate| candidate == resource)
    }

    fn stage_commit_string(&mut self, resource: &ZwpInputMethodV2, text: String) {
        if text.len() <= MAX_INPUT_METHOD_TEXT_BYTES
            && !text.contains('\0')
            && let Some(instance) = self
                .instance
                .as_mut()
                .filter(|instance| instance.resource == *resource)
        {
            instance.pending.commit_string = Some(text);
        }
    }

    fn stage_preedit(
        &mut self,
        resource: &ZwpInputMethodV2,
        text: String,
        cursor_begin: i32,
        cursor_end: i32,
    ) {
        let cursor_valid = (cursor_begin == -1 && cursor_end == -1)
            || (cursor_begin >= 0
                && cursor_end >= 0
                && usize::try_from(cursor_begin)
                    .is_ok_and(|cursor| cursor <= text.len() && text.is_char_boundary(cursor))
                && usize::try_from(cursor_end)
                    .is_ok_and(|cursor| cursor <= text.len() && text.is_char_boundary(cursor)));
        if text.len() <= MAX_INPUT_METHOD_TEXT_BYTES
            && !text.contains('\0')
            && cursor_valid
            && let Some(instance) = self
                .instance
                .as_mut()
                .filter(|instance| instance.resource == *resource)
        {
            instance.pending.preedit_string = Some((text, cursor_begin, cursor_end));
        }
    }

    fn stage_delete(&mut self, resource: &ZwpInputMethodV2, before: u32, after: u32) {
        if let Some(instance) = self
            .instance
            .as_mut()
            .filter(|instance| instance.resource == *resource)
        {
            instance.pending.delete_surrounding = Some((before, after));
        }
    }

    fn commit(
        &mut self,
        resource: &ZwpInputMethodV2,
        serial: u32,
    ) -> Option<(EditorEndpoint, InputMethodTransaction, bool)> {
        let current_endpoint = self.editor.as_ref()?.endpoint.clone();
        let instance = self
            .instance
            .as_mut()
            .filter(|instance| instance.resource == *resource)?;
        let transaction = std::mem::take(&mut instance.pending);
        if !instance.active {
            return None;
        }
        if !instance
            .active_endpoint
            .as_ref()
            .is_some_and(|active| active.same_editor(&current_endpoint))
        {
            return None;
        }
        instance.active_endpoint = Some(current_endpoint.clone());
        Some((current_endpoint, transaction, serial == instance.serial))
    }

    fn register_popup(&mut self, role: ZwpInputPopupSurfaceV2, surface: WlSurface) -> bool {
        self.popups.retain(InputMethodPopup::alive);
        if self.popups.len() >= MAX_INPUT_METHOD_POPUPS {
            return false;
        }
        let rectangle = self
            .editor
            .as_ref()
            .and_then(|editor| editor.cursor_rectangle)
            .unwrap_or_default();
        role.text_input_rectangle(
            rectangle.loc.x,
            rectangle.loc.y,
            rectangle.size.w,
            rectangle.size.h,
        );
        self.popups.push(InputMethodPopup { role, surface });
        true
    }

    fn unregister_popup(&mut self, role: &ZwpInputPopupSurfaceV2) -> bool {
        let previous = self.popups.len();
        self.popups.retain(|popup| popup.role != *role);
        self.popups.len() != previous
    }

    pub(super) fn visible_popups(&mut self) -> Vec<InputMethodPopup> {
        self.popups.retain(InputMethodPopup::alive);
        let visible = self
            .instance
            .as_ref()
            .is_some_and(|instance| instance.active && instance.resource.is_alive());
        if visible {
            self.popups.clone()
        } else {
            Vec::new()
        }
    }

    fn active_editor_ref(&self) -> Option<&EditorSnapshot> {
        let instance = self
            .instance
            .as_ref()
            .filter(|instance| instance.active && instance.resource.is_alive())?;
        let editor = self.editor.as_ref()?;
        instance
            .active_endpoint
            .as_ref()
            .is_some_and(|endpoint| endpoint.same_editor(&editor.endpoint))
            .then_some(editor)
    }

    pub(super) fn active_editor(&self) -> Option<EditorSnapshot> {
        self.active_editor_ref().cloned()
    }

    /// Whether an input method client is active on the focused editor.
    pub(super) fn serves_editor(&self) -> bool {
        self.instance
            .as_ref()
            .is_some_and(|instance| instance.active)
    }

    pub(super) fn flutter_editor_active(&self) -> bool {
        self.active_editor_ref()
            .is_some_and(|editor| matches!(&editor.endpoint, EditorEndpoint::Flutter { .. }))
    }

    pub(super) fn owns_popup_surface(&self, surface: &WlSurface) -> bool {
        self.popup_root_surface(surface).is_some()
    }

    pub(super) fn popup_root_surface(&self, surface: &WlSurface) -> Option<WlSurface> {
        let mut root = surface.clone();
        while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
            root = parent;
        }
        self.popups
            .iter()
            .any(|popup| popup.surface == root && popup.alive())
            .then_some(root)
    }

    pub(super) fn queue_flutter_transaction(
        &mut self,
        generation: u64,
        client_id: i64,
        transaction: InputMethodTransaction,
    ) {
        const MAX_PENDING: usize = 64;
        if self.flutter_transactions.len() >= MAX_PENDING {
            self.flutter_transactions.pop_front();
            warn!("dropped oldest pending Flutter input-method transaction");
        }
        self.flutter_transactions
            .push_back((generation, client_id, transaction));
    }

    pub(super) fn drain_flutter_transactions(
        &mut self,
    ) -> impl Iterator<Item = (u64, i64, InputMethodTransaction)> + '_ {
        self.flutter_transactions.drain(..)
    }

    fn keyboard_route(&self) -> InputMethodKeyboardRoute {
        self.keyboard_route.clone()
    }

    fn refresh_keyboard(
        route: &InputMethodKeyboardRoute,
        keyboard: &KeyboardHandle<RuntimeState>,
        state: &mut RuntimeState,
        repeat_rate: i32,
        repeat_delay: i32,
    ) {
        let Some(resource) = route.resource() else {
            return;
        };
        let keymap = keyboard.with_xkb_state(state, |context| {
            let xkb = context.xkb().lock().unwrap();
            // SAFETY: the keymap is borrowed only while the XKB mutex is held.
            KeymapFile::new(unsafe { xkb.keymap() })
        });
        if let Err(error) = keymap.with_fd(false, |fd, size| {
            resource.keymap(KeymapFormat::XkbV1, fd, size as u32);
        }) {
            warn!(%error, "could not send input-method keymap");
        }
        resource.repeat_info(repeat_rate, repeat_delay);
        let modifiers = keyboard.modifier_state().serialized;
        resource.modifiers(
            SERIAL_COUNTER.next_serial().into(),
            modifiers.depressed,
            modifiers.latched,
            modifiers.locked,
            modifiers.layout_effective,
        );
    }
}

fn change_cause(raw: u32) -> ChangeCause {
    match raw {
        1 => ChangeCause::Other,
        _ => ChangeCause::InputMethod,
    }
}

fn content_purpose(raw: u32) -> ContentPurpose {
    match raw {
        1 => ContentPurpose::Alpha,
        2 => ContentPurpose::Digits,
        3 => ContentPurpose::Number,
        4 => ContentPurpose::Phone,
        5 => ContentPurpose::Url,
        6 => ContentPurpose::Email,
        7 => ContentPurpose::Name,
        8 => ContentPurpose::Password,
        9 => ContentPurpose::Pin,
        10 => ContentPurpose::Date,
        11 => ContentPurpose::Time,
        12 => ContentPurpose::Datetime,
        13 => ContentPurpose::Terminal,
        _ => ContentPurpose::Normal,
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct InputMethodUserData {
    accepted: bool,
}

#[derive(Clone, Debug)]
pub(super) struct InputMethodPopupUserData {
    accepted: bool,
}

#[derive(Clone, Debug)]
pub(super) struct InputMethodKeyboardUserData {
    accepted: bool,
}

#[derive(Debug)]
pub(super) struct VirtualKeyboardUserData {
    accepted: bool,
    /// A program's keyboard while the automation protocols are on, served
    /// by `input/virtual_keyboard.rs`, rather than the input method's.
    program: bool,
    keymap_ready: AtomicBool,
    companion: Mutex<CompanionKeys>,
}

impl VirtualKeyboardUserData {
    fn new(accepted: bool, program: bool) -> Self {
        Self {
            accepted,
            program,
            keymap_ready: AtomicBool::new(false),
            companion: Mutex::default(),
        }
    }

    fn ready(&self) -> bool {
        self.keymap_ready.load(Ordering::Acquire)
    }
}

fn virtual_key_state(raw: u32) -> Option<KeyState> {
    match raw {
        0 => Some(KeyState::Released),
        1 => Some(KeyState::Pressed),
        _ => None,
    }
}

fn forward_virtual_modifiers(
    keyboard: &KeyboardHandle<RuntimeState>,
    state: &mut RuntimeState,
    serialized: SerializedMods,
) {
    // The companion virtual keyboard uses the keymap Denial supplied to the
    // input-method grab, so its modifier indices are compatible with the seat.
    // Decode its masks in an isolated XKB state and publish them to the seat's
    // current focus without replacing the compositor-owned physical state.
    let modifiers = keyboard.with_xkb_state(state, |context| {
        let xkb = context.xkb().lock().unwrap();
        // SAFETY: the keymap is borrowed only while the XKB mutex is held.
        let mut virtual_state = xkb::State::new(unsafe { xkb.keymap() });
        virtual_state.update_mask(
            serialized.depressed,
            serialized.latched,
            serialized.locked,
            0,
            0,
            serialized.layout_effective,
        );
        let mut modifiers = ModifiersState::default();
        modifiers.update_with(&virtual_state);
        // Preserve the exact protocol masks rather than a lossy high-level
        // round trip through ModifiersState.
        modifiers.serialized = serialized;
        modifiers
    });

    if let Some((seat, focus)) = state
        .wayland
        .as_ref()
        .and_then(|frontend| Some((frontend.seat.clone(), keyboard.current_focus()?)))
    {
        focus.modifiers(&seat, state, modifiers, SERIAL_COUNTER.next_serial());
    }
}

/// The seat's modifiers with an X11 modifier mask's held as well.
fn with_x11_mask(
    keyboard: &KeyboardHandle<RuntimeState>,
    state: &mut RuntimeState,
    mask: u32,
) -> SerializedMods {
    const X11_MODIFIERS: [&str; 8] = [
        "Shift", "Lock", "Control", "Mod1", "Mod2", "Mod3", "Mod4", "Mod5",
    ];
    let mut modifiers = keyboard.modifier_state().serialized;
    modifiers.depressed |= keyboard.with_xkb_state(state, |context| {
        let xkb = context.xkb().lock().unwrap();
        // SAFETY: the keymap is borrowed only while the XKB mutex is held.
        let keymap = unsafe { xkb.keymap() };
        X11_MODIFIERS
            .iter()
            .enumerate()
            .filter(|&(bit, _)| mask & (1 << bit) != 0)
            .map(|(_, name)| keymap.mod_get_index(name))
            .filter(|&index| index < 32)
            .fold(0, |depressed, index| depressed | 1 << index)
    });
    modifiers
}

impl GlobalDispatch<ZwpVirtualKeyboardManagerV1, ()> for RuntimeState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpVirtualKeyboardManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        security_context::is_public_session_client(&client)
    }
}

impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for RuntimeState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpVirtualKeyboardManagerV1,
        request: zwp_virtual_keyboard_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwp_virtual_keyboard_manager_v1::Request::CreateVirtualKeyboard { seat, id } => {
                let (on_seat, input_method) =
                    state.wayland.as_ref().map_or((false, false), |frontend| {
                        (
                            Seat::<RuntimeState>::from_resource(&seat)
                                .is_some_and(|seat| seat == frontend.seat),
                            frontend
                                .input_method
                                .can_register_virtual_keyboard(&client.id()),
                        )
                    });
                if on_seat && input_method {
                    let keyboard = data_init.init(id, VirtualKeyboardUserData::new(true, false));
                    if let Some(frontend) = state.wayland.as_mut() {
                        frontend.input_method.register_virtual_keyboard(keyboard);
                    }
                    return;
                }
                // Any other program, while the user allows automation.
                let keyboard = data_init.init(id, VirtualKeyboardUserData::new(on_seat, true));
                let admitted = on_seat
                    && state.wayland.as_mut().is_some_and(|frontend| {
                        let automation_on = frontend.settings.automation_protocols();
                        frontend
                            .virtual_keyboards
                            .admit(automation_on, client, &keyboard)
                    });
                if !admitted {
                    resource.post_error(
                        zwp_virtual_keyboard_manager_v1::Error::Unauthorized,
                        "virtual keyboard is restricted to Denial's active input method, \
                         and to programs while the automation protocols are on in Settings",
                    );
                }
            }
            _ => unreachable!(),
        }
    }
}

impl Dispatch<ZwpVirtualKeyboardV1, VirtualKeyboardUserData> for RuntimeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwpVirtualKeyboardV1,
        request: zwp_virtual_keyboard_v1::Request,
        data: &VirtualKeyboardUserData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if !data.accepted {
            return;
        }
        if data.program {
            super::input::virtual_keyboard::request(state, resource, request);
            return;
        }
        match request {
            zwp_virtual_keyboard_v1::Request::Keymap {
                format,
                fd: _,
                size,
            } => {
                if format == u32::from(KeymapFormat::XkbV1)
                    && size > 0
                    && size <= MAX_VIRTUAL_KEYMAP_BYTES
                {
                    data.keymap_ready.store(true, Ordering::Release);
                } else {
                    resource.post_error(
                        zwp_virtual_keyboard_v1::Error::NoKeymap,
                        "invalid virtual-keyboard keymap",
                    );
                }
            }
            zwp_virtual_keyboard_v1::Request::Key {
                time: _,
                key,
                state: key_state,
            } => {
                if !data.ready() {
                    resource.post_error(
                        zwp_virtual_keyboard_v1::Error::NoKeymap,
                        "virtual-keyboard key event arrived before its keymap",
                    );
                    return;
                }
                let Some(key_state) = virtual_key_state(key_state) else {
                    warn!(key_state, "discarding invalid virtual-keyboard key state");
                    return;
                };
                if key > MAX_VIRTUAL_KEYCODE {
                    warn!(key, "discarding out-of-range virtual-keyboard keycode");
                    return;
                }
                let Some(keyboard) = state.wayland.as_ref().and_then(|frontend| {
                    frontend
                        .input_method
                        .accepts_virtual_keyboard(resource)
                        .then(|| frontend.seat.get_keyboard())?
                }) else {
                    return;
                };
                let action = {
                    let mut companion = data
                        .companion
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    match key_state {
                        KeyState::Pressed => {
                            companion.press(key, state.fcitx_keyboard.handed_back(key))
                        }
                        KeyState::Released => companion.release(key),
                    }
                };
                let CompanionKey::Forward { mask, restore } = action else {
                    return;
                };
                // An input method stamps its keys as it likes: fcitx gives a
                // shell key it hands back the time of the last key it got
                // from the seat, or 0. Android drops keys that look old.
                let time = InputTime::now();
                if let Some(mask) = mask {
                    let modifiers = with_x11_mask(&keyboard, state, mask);
                    forward_virtual_modifiers(&keyboard, state, modifiers);
                }
                forward_virtual_key(&keyboard, state, key, key_state, time);
                if restore {
                    let modifiers = keyboard.modifier_state().serialized;
                    forward_virtual_modifiers(&keyboard, state, modifiers);
                }
            }
            zwp_virtual_keyboard_v1::Request::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
            } => {
                if !data.ready() {
                    resource.post_error(
                        zwp_virtual_keyboard_v1::Error::NoKeymap,
                        "virtual-keyboard modifiers arrived before its keymap",
                    );
                    return;
                }
                let keyboard = state.wayland.as_ref().and_then(|frontend| {
                    frontend
                        .input_method
                        .accepts_virtual_keyboard(resource)
                        .then(|| frontend.seat.get_keyboard())?
                });
                if let Some(keyboard) = keyboard {
                    forward_virtual_modifiers(
                        &keyboard,
                        state,
                        SerializedMods {
                            depressed: mods_depressed,
                            latched: mods_latched,
                            locked: mods_locked,
                            layout_effective: group,
                        },
                    );
                }
            }
            zwp_virtual_keyboard_v1::Request::Destroy => {}
            _ => unreachable!(),
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwpVirtualKeyboardV1,
        data: &VirtualKeyboardUserData,
    ) {
        if data.program {
            super::input::virtual_keyboard::destroyed(state, resource);
        } else if data.accepted
            && let Some(frontend) = state.wayland.as_mut()
        {
            frontend.input_method.unregister_virtual_keyboard(resource);
        }
    }
}

impl GlobalDispatch<ZwpInputMethodManagerV2, ()> for RuntimeState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpInputMethodManagerV2>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        security_context::is_public_session_client(&client)
    }
}

impl Dispatch<ZwpInputMethodManagerV2, ()> for RuntimeState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &ZwpInputMethodManagerV2,
        request: zwp_input_method_manager_v2::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwp_input_method_manager_v2::Request::GetInputMethod { seat, input_method } => {
                let accepted = state.wayland.as_ref().is_some_and(|frontend| {
                    Seat::<RuntimeState>::from_resource(&seat)
                        .is_some_and(|seat| seat == frontend.seat)
                        && frontend.input_method.can_register()
                });
                let resource = data_init.init(input_method, InputMethodUserData { accepted });
                if accepted {
                    if let Some(frontend) = state.wayland.as_mut() {
                        frontend
                            .input_method
                            .register(resource.clone(), client.id());
                    }
                    state.scene_sync.mark_dirty();
                } else {
                    resource.unavailable();
                }
            }
            zwp_input_method_manager_v2::Request::Destroy => {}
            _ => unreachable!(),
        }
    }
}

impl Dispatch<ZwpInputMethodV2, InputMethodUserData> for RuntimeState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwpInputMethodV2,
        request: zwp_input_method_v2::Request,
        data: &InputMethodUserData,
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if !data.accepted {
            return;
        }
        match request {
            zwp_input_method_v2::Request::CommitString { text } => {
                if let Some(frontend) = state.wayland.as_mut() {
                    frontend.input_method.stage_commit_string(resource, text);
                }
            }
            zwp_input_method_v2::Request::SetPreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => {
                if let Some(frontend) = state.wayland.as_mut() {
                    frontend
                        .input_method
                        .stage_preedit(resource, text, cursor_begin, cursor_end);
                }
            }
            zwp_input_method_v2::Request::DeleteSurroundingText {
                before_length,
                after_length,
            } => {
                if let Some(frontend) = state.wayland.as_mut() {
                    frontend
                        .input_method
                        .stage_delete(resource, before_length, after_length);
                }
            }
            zwp_input_method_v2::Request::Commit { serial } => {
                let committed = state
                    .wayland
                    .as_mut()
                    .and_then(|frontend| frontend.input_method.commit(resource, serial));
                if let Some((endpoint, transaction, serial_matches)) = committed {
                    let delivered = match endpoint {
                        EditorEndpoint::Wayland {
                            resource,
                            serial,
                            surface,
                        } => state.wayland.as_mut().is_some_and(|frontend| {
                            if transaction.writes() {
                                frontend.note_client_text(&surface);
                            }
                            frontend.text_input.apply_input_method(
                                &resource,
                                serial,
                                &transaction,
                                serial_matches,
                            )
                        }),
                        EditorEndpoint::Flutter {
                            generation,
                            client_id,
                            ..
                        } => {
                            if !serial_matches {
                                debug!(
                                    generation,
                                    client_id, "discarded stale Flutter input-method transaction"
                                );
                                false
                            } else if let Some(frontend) = state.wayland.as_mut() {
                                frontend.input_method.queue_flutter_transaction(
                                    generation,
                                    client_id,
                                    transaction,
                                );
                                true
                            } else {
                                false
                            }
                        }
                    };
                    if !delivered {
                        debug!("input-method transaction lost its active editor");
                    }
                }
            }
            zwp_input_method_v2::Request::GetInputPopupSurface { id, surface } => {
                let accepted = state
                    .wayland
                    .as_ref()
                    .is_some_and(|frontend| frontend.input_method.accepts(resource))
                    && (give_role(&surface, INPUT_POPUP_SURFACE_ROLE).is_ok()
                        || get_role(&surface) == Some(INPUT_POPUP_SURFACE_ROLE));
                if !accepted && get_role(&surface).is_some() {
                    resource.post_error(0u32, "surface already has a role");
                }
                let role = data_init.init(id, InputMethodPopupUserData { accepted });
                if accepted
                    && let Some(frontend) = state.wayland.as_mut()
                    && frontend.input_method.register_popup(role, surface)
                {
                    state.scene_sync.mark_dirty();
                }
            }
            zwp_input_method_v2::Request::GrabKeyboard { keyboard } => {
                install_keyboard_grab(state, resource, keyboard, data_init);
            }
            zwp_input_method_v2::Request::Destroy => {}
            _ => unreachable!(),
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwpInputMethodV2,
        data: &InputMethodUserData,
    ) {
        if data.accepted
            && state
                .wayland
                .as_mut()
                .is_some_and(|frontend| frontend.input_method.unregister(resource))
        {
            state.scene_sync.mark_dirty();
        }
    }
}

fn install_keyboard_grab(
    state: &mut RuntimeState,
    owner: &ZwpInputMethodV2,
    keyboard_resource: New<ZwpInputMethodKeyboardGrabV2>,
    data_init: &mut DataInit<'_, RuntimeState>,
) {
    let accepted = state
        .wayland
        .as_ref()
        .is_some_and(|frontend| frontend.input_method.accepts(owner));
    let resource = data_init.init(keyboard_resource, InputMethodKeyboardUserData { accepted });
    if !accepted {
        return;
    }
    let Some((keyboard, route, repeat_rate, repeat_delay)) =
        state.wayland.as_ref().and_then(|frontend| {
            Some((
                frontend.seat.get_keyboard()?,
                frontend.input_method.keyboard_route(),
                i32::try_from(frontend.settings.keyboard().repeat_rate_hz).ok()?,
                i32::try_from(frontend.settings.keyboard().repeat_delay_ms).ok()?,
            ))
        })
    else {
        return;
    };
    route.install(resource);
    InputMethodManager::refresh_keyboard(&route, &keyboard, state, repeat_rate, repeat_delay);
}

pub(super) fn refresh_keyboard_grab(state: &mut RuntimeState, repeat_rate: i32, repeat_delay: i32) {
    let Some((keyboard, route)) = state.wayland.as_ref().and_then(|frontend| {
        Some((
            frontend.seat.get_keyboard()?,
            frontend.input_method.keyboard_route(),
        ))
    }) else {
        return;
    };
    InputMethodManager::refresh_keyboard(&route, &keyboard, state, repeat_rate, repeat_delay);
}

impl Dispatch<ZwpInputPopupSurfaceV2, InputMethodPopupUserData> for RuntimeState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwpInputPopupSurfaceV2,
        request: zwp_input_popup_surface_v2::Request,
        _data: &InputMethodPopupUserData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwp_input_popup_surface_v2::Request::Destroy => {}
            _ => unreachable!(),
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwpInputPopupSurfaceV2,
        data: &InputMethodPopupUserData,
    ) {
        if data.accepted
            && state
                .wayland
                .as_mut()
                .is_some_and(|frontend| frontend.input_method.unregister_popup(resource))
        {
            state.scene_sync.mark_dirty();
        }
    }
}

impl Dispatch<ZwpInputMethodKeyboardGrabV2, InputMethodKeyboardUserData> for RuntimeState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwpInputMethodKeyboardGrabV2,
        request: zwp_input_method_keyboard_grab_v2::Request,
        _data: &InputMethodKeyboardUserData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwp_input_method_keyboard_grab_v2::Request::Release => {}
            _ => unreachable!(),
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwpInputMethodKeyboardGrabV2,
        data: &InputMethodKeyboardUserData,
    ) {
        if data.accepted
            && let Some(frontend) = state.wayland.as_ref()
        {
            frontend.input_method.keyboard_route.remove(resource);
        }
    }
}

#[path = "input_method/companion_keys.rs"]
mod companion_keys;

use companion_keys::{CompanionKey, CompanionKeys};

#[cfg(test)]
mod tests {
    use super::{EditorPublication, InputMethodTransaction, KeyboardRouteState};

    #[test]
    fn only_text_is_writing() {
        let empty = InputMethodTransaction::default();
        assert!(!empty.writes());
        // Fcitx clears its preedit in each editor the focus reaches.
        assert!(
            !InputMethodTransaction {
                preedit_string: Some((String::new(), 0, 0)),
                ..empty.clone()
            }
            .writes()
        );
        assert!(
            InputMethodTransaction {
                preedit_string: Some(("ni".to_owned(), 2, 2)),
                ..empty.clone()
            }
            .writes()
        );
        assert!(
            InputMethodTransaction {
                commit_string: Some("a".to_owned()),
                ..empty
            }
            .writes()
        );
    }

    #[test]
    fn committed_enable_reactivates_an_existing_input_method() {
        assert!(EditorPublication::Activation.sends_activate(true));
        assert!(EditorPublication::Activation.sends_activate(false));
        assert!(!EditorPublication::Update.sends_activate(true));
        assert!(EditorPublication::Update.sends_activate(false));
    }

    #[test]
    fn replacing_keyboard_grab_preserves_active_editor_route() {
        let mut route = KeyboardRouteState::<u32>::default();
        route.editor_active = true;
        route.install_resource(1);

        // Fcitx releases the preceding grab before requesting a replacement
        // for every activate event. The resource gap must not deactivate the
        // editor-level route.
        route.remove_resource(&1);
        assert!(route.resource.is_none());
        assert!(route.editor_active);

        route.install_resource(2);
        assert_eq!(route.resource, Some(2));
        assert!(route.editor_active);
    }
}
