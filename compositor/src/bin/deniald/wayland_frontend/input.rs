use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::ffi::OsStr;
use std::sync::atomic::{AtomicU64, Ordering};

use denial_core::topology::OutputTransform;
use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Device, DeviceCapability, Event,
    GestureBeginEvent, GestureEndEvent, GestureSwipeUpdateEvent, InputBackend, InputEvent,
    InputTime, KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
    PointerMotionEvent, TouchEvent,
};
use smithay::backend::input::{Switch, SwitchState, SwitchToggleEvent};
use smithay::backend::libinput::{LibinputInputBackend, LibinputSessionInterface};
use smithay::backend::session::Session;
use smithay::backend::session::libseat::LibSeatSession;
use smithay::desktop::{WindowSurfaceType, utils::under_from_surface_tree};
use smithay::input::Seat;
use smithay::input::keyboard::{FilterResult, KeyboardHandle, Keycode};
use smithay::input::keyboard::{XkbConfig, xkb};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, MotionEvent, PointerHandle, RelativeMotionEvent,
};
use smithay::input::pointer::{CursorImageStatus, Focus, GrabStartData, PointerGrab};
use smithay::input::touch::{DownEvent, MotionEvent as TouchMotionEvent, UpEvent};
use smithay::reexports::calloop::EventLoop;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::input::{AccelProfile, Device as LibinputDevice, Libinput, TapButtonMap};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::Serial;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER};
use smithay::wayland::compositor::get_parent;
use smithay::wayland::pointer_constraints::{PointerConstraint, with_pointer_constraint};
use tracing::{info, warn};

use super::super::PendingWindowEvent;
use super::super::lifecycle::ShutdownReason;
use super::super::native_shortcut::{
    ShortcutAction, ShortcutDisposition, ShortcutGesture, ShortcutTarget, is_shortcut_button,
    wheel_turn,
};
use super::super::output_policy::is_internal_panel;
use super::super::settings::KeyboardSettings;
use super::super::settings::{MouseSettings, TouchpadSettings};
use super::super::wake_gestures;
use super::super::window_grab::{
    LocalFlutterWindowGrab, MoveSurfaceGrab, ResizeEdges, ResizeSurfaceGrab, TileMoveGrab,
    TileResizeGrab, checked_pointer_grab,
};
use super::super::window_layout::{LayoutDirection, LayoutResizeEdges};
use super::super::wire::{
    InputLayoutSnapshot, InputWindowRegion, WindowPlacementChange, WindowPlacementPhase,
};
use super::super::{
    RuntimeState, V120_UNITS_PER_WHEEL_STEP, WHEEL_ANGLE_PER_STEP, logical_axis_scroll_delta,
};
use super::ClientSurface;
use super::ClientTouchPress;
use super::FastRectHit;
use super::FlutterPointerPress;
use super::FlutterTouchPress;
use super::WaylandFrontend;
use super::input_source::{InputBatchEvent, LibinputBatchSource};
use super::touch_gestures::{
    self, TouchGestureUpdate, TouchWindowTarget, WINDOW_TOUCH_CORNER_SIZE,
    WINDOW_TOUCH_STRIP_HEIGHT,
};

#[path = "input/edge_swipe.rs"]
pub(super) mod edge_swipe;
#[path = "input/eis.rs"]
pub(super) mod eis;
#[path = "input/emulated.rs"]
mod emulated;
#[path = "input/fcitx.rs"]
mod fcitx;
#[path = "input/flutter_route.rs"]
pub(super) mod flutter_route;
#[path = "input/tablet.rs"]
mod tablet;
#[path = "input/trigger_touch.rs"]
mod trigger_touch;
#[path = "input/virtual_keyboard.rs"]
pub(super) mod virtual_keyboard;
#[path = "input/virtual_pointer.rs"]
pub(super) mod virtual_pointer;

pub(super) use flutter_route::begin_shell_window_grab;
pub(super) use flutter_route::claim_widget_touch;
use flutter_route::process_flutter_input_event;
pub(crate) use flutter_route::reconcile_flutter_pointer_route;
pub(super) use flutter_route::release_client_geometry_for_shell_grab;

/// Cancel the whole client sequence before retiring any of its surface routes.
/// wl_touch.cancel is client-wide, not a per-slot or per-surface event.
/// For widget surfaces (`denial-widget-v1`), use per-instance `cancel_touch`
/// and silently retire those slots instead so other surfaces on the same client
/// connection remain unaffected.
pub(super) fn cancel_touch_for_surface(state: &mut RuntimeState, surface: &WlSurface) -> bool {
    let widget_id = state.frontend().widgets.widget_id_for_surface(surface);
    if let Some(widget_id) = widget_id {
        let (touch, widget_slots, affected) = {
            let frontend = state.frontend();
            let touch = frontend.seat.get_touch().expect("seat has no touch");
            let widget_slots: Vec<i32> = frontend
                .client_touch_routes
                .iter()
                .filter_map(|(&slot, route)| (route.widget_id == Some(widget_id)).then_some(slot))
                .collect();
            let grab_matches = touch
                .with_grab(|_, grab| {
                    grab.downcast_ref::<denial_core::touch_grab::TouchSessionGrab<RuntimeState>>()
                        .and_then(|grab| grab.focus())
                        .is_some_and(|focus| {
                            frontend.widgets.widget_id_for_surface(focus) == Some(widget_id)
                        })
                })
                .unwrap_or(false);
            let affected = !widget_slots.is_empty() || grab_matches;
            (touch, widget_slots, affected)
        };
        if affected {
            let retire_slots: Vec<smithay::backend::input::TouchSlot> = widget_slots
                .iter()
                .map(|&slot| Some(slot as u32).into())
                .collect();
            denial_core::touch_grab::retire_touch_slots(&touch, state, &retire_slots);
            let frontend = state.frontend_mut();
            for slot in widget_slots {
                frontend.client_touch_routes.remove(&slot);
                frontend.edge_swipe_candidates.remove(&slot);
                if frontend.flutter_observed_touch_slots.remove(&slot).is_some() {
                    frontend.flutter_touch_slots.insert(slot);
                }
            }
            if frontend.client_touch_routes.is_empty() {
                frontend.client_touch_frame_pending = false;
            }
            frontend.widgets.send_cancel_touch(widget_id);
        }
        return affected;
    }

    let frontend = state.frontend();
    let touch = frontend.seat.get_touch().expect("seat has no touch");
    let belongs_to_surface = |focus: &WlSurface| {
        let mut current = Some(focus.clone());
        while let Some(candidate) = current {
            if &candidate == surface {
                return true;
            }
            current = smithay::wayland::compositor::get_parent(&candidate);
        }
        if frontend.owning_toplevel_surface(focus).as_ref() == Some(surface) {
            return true;
        }
        false
    };
    let affected = touch
        .with_grab(|_, grab| {
            grab.downcast_ref::<denial_core::touch_grab::TouchSessionGrab<RuntimeState>>()
                .and_then(|grab| grab.focus())
                .is_some_and(|focus| belongs_to_surface(focus))
        })
        .unwrap_or(false);
    let affected = affected
        || frontend.client_touch_routes.values().any(|route| {
            belongs_to_surface(&route.surface) || route.layer_root.as_ref() == Some(surface)
        });
    if affected {
        touch.cancel(state);
        {
            let frontend = state.frontend_mut();
            frontend.client_touch_routes.clear();
            frontend.edge_swipe_candidates.clear();
            frontend.client_touch_frame_pending = false;
        }
    }
    affected
}

fn resolve_touch_output_index(
    frontend: &WaylandFrontend,
    device: &LibinputDevice,
) -> Option<usize> {
    if let Some(name) = device.output_name() {
        return frontend
            .outputs
            .iter()
            .position(|output| output.connector == name.as_ref());
    }
    frontend
        .outputs
        .iter()
        .position(|output| {
            ["DSI-", "eDP-", "LVDS-"]
                .iter()
                .any(|prefix| output.connector.starts_with(prefix))
        })
        .or_else(|| {
            frontend
                .outputs
                .iter()
                .position(|output| output.logical_geometry == frontend.touch_bounds)
        })
}

/// Whether `device` is the touchscreen of a built-in panel that the display
/// policy keeps dark: covered by the lid or a monitor, or left off by
/// `disabled=`. Its contacts do nothing, as on a panel that is asleep; they
/// never land on another output where the user cannot see them.
fn touchscreen_on_dark_panel(frontend: &WaylandFrontend, device: &LibinputDevice) -> bool {
    !frontend.dark_panels.is_empty()
        && touch_on_dark_panel(
            device.output_name().as_deref(),
            &frontend.dark_panels,
            frontend
                .outputs
                .iter()
                .map(|output| output.connector.as_str()),
        )
}

/// The rule behind [`touchscreen_on_dark_panel`]. An output binding names
/// the panel a touchscreen belongs to. Without one, a touchscreen belongs to
/// the built-in panel, as [`resolve_touch_output_index`] maps it, and is dark
/// while no built-in panel is `lit`.
fn touch_on_dark_panel<'a>(
    binding: Option<&str>,
    dark_panels: &[String],
    mut lit: impl Iterator<Item = &'a str>,
) -> bool {
    match binding {
        Some(output) => dark_panels.iter().any(|panel| panel == output),
        None => !dark_panels.is_empty() && !lit.any(is_internal_panel),
    }
}

pub(super) fn touch_output_for_device<'a>(
    frontend: &'a WaylandFrontend,
    device: &LibinputDevice,
) -> Option<&'a super::WaylandOutput> {
    let sysname = device.sysname();
    let cache = frontend.output_window_membership.touch_device_outputs();
    if let Some(&cached) = cache.borrow().get(sysname) {
        match cached {
            Some((index, id)) => {
                if let Some(output) = frontend.outputs.get(index).filter(|o| o.id == id) {
                    return Some(output);
                }
            }
            None => return None,
        }
    }
    let resolved = resolve_touch_output_index(frontend, device)
        .map(|index| (index, frontend.outputs[index].id));
    cache.borrow_mut().insert(sysname.to_owned(), resolved);
    resolved.map(|(index, _)| &frontend.outputs[index])
}

fn touch_device_mapping(
    frontend: &WaylandFrontend,
    device: &LibinputDevice,
) -> (Rectangle<i32, Logical>, OutputTransform) {
    touch_output_for_device(frontend, device)
        .map(|output| (output.logical_geometry, output.transform))
        .unwrap_or((frontend.touch_bounds, frontend.touch_transform))
}

fn output_bound_absolute_position<E>(
    event: &E,
    bounds: Rectangle<i32, Logical>,
    transform: OutputTransform,
) -> Point<f64, Logical>
where
    E: AbsolutePositionEvent<LibinputInputBackend>,
{
    project_touch_position(
        bounds,
        transform,
        event.x_transformed(1),
        event.y_transformed(1),
    )
}

fn project_touch_position(
    bounds: Rectangle<i32, Logical>,
    transform: OutputTransform,
    x: f64,
    y: f64,
) -> Point<f64, Logical> {
    let (x, y) = transform.native_to_logical(x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
    let left = f64::from(bounds.loc.x);
    let top = f64::from(bounds.loc.y);
    // Output bounds are half-open, including at transformed touch endpoints.
    Point::from((
        (left + x * f64::from(bounds.size.w))
            .clamp(left, (left + f64::from(bounds.size.w)).next_down()),
        (top + y * f64::from(bounds.size.h))
            .clamp(top, (top + f64::from(bounds.size.h)).next_down()),
    ))
}

#[cfg(test)]
mod dark_panel_touch_tests {
    use super::touch_on_dark_panel;

    fn dark(binding: Option<&str>, dark_panels: &[&str], lit: &[&str]) -> bool {
        let dark_panels = dark_panels
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>();
        touch_on_dark_panel(binding, &dark_panels, lit.iter().copied())
    }

    #[test]
    fn an_unbound_touchscreen_is_dark_while_no_built_in_panel_is_lit() {
        assert!(dark(None, &["DSI-1"], &["DP-1"]));
        assert!(!dark(None, &[], &["DP-1"]));
        assert!(!dark(None, &[], &["DSI-1", "DP-1"]));
        // A second panel still lit keeps the unbound touchscreen working.
        assert!(!dark(None, &["DSI-1"], &["DSI-2", "DP-1"]));
    }

    #[test]
    fn a_binding_names_the_panel_a_touchscreen_belongs_to() {
        assert!(dark(Some("DSI-1"), &["DSI-1"], &["DSI-2"]));
        assert!(!dark(Some("DSI-2"), &["DSI-1"], &["DSI-2"]));
        // A touch monitor bound to its own output is never a panel's.
        assert!(!dark(Some("DP-1"), &["DSI-1"], &["DP-1"]));
    }
}

#[cfg(test)]
mod absolute_touch_bounds_tests {
    use super::*;
    #[test]
    fn edge_contacts_remain_on_their_associated_output_after_rotation() {
        let bounds = Rectangle::new((-800, 150).into(), (800, 600).into());
        for transform in [
            OutputTransform::Normal,
            OutputTransform::Rotate90,
            OutputTransform::Rotate180,
            OutputTransform::Rotate270,
        ] {
            for (x, y) in [(0.0, 0.0), (1.0, 1.0), (0.0, 1.0), (1.0, 0.0)] {
                let position = project_touch_position(bounds, transform, x, y);
                assert!(position.x >= -800.0 && position.x < 0.0);
                assert!(position.y >= 150.0 && position.y < 750.0);
            }
        }
    }
}

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const MAX_CLIENT_POINTER_PRESSES: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ShellKeyStroke {
    pub(super) evdev_keycode: u32,
    pub(super) shift: bool,
    /// The AltGr key to hold, for a character on the layout's third level.
    pub(super) level3: Option<u32>,
}

const XKB_KEYCODE_OFFSET: u32 = 8;
const LEFT_SHIFT: u32 = 42;

/// The keys a character is typed with: the main block, keypad aside, so
/// digits and signs come from the row a hand would use. The key between
/// left Shift and Z comes last: only ISO keyboards have it, and a US layout
/// elsewhere reads it as another key.
const SHELL_TEXT_KEY_GROUPS: [&[u32]; 2] = [&SHELL_MAIN_KEYS, &[KEY_102ND]];

const KEY_102ND: u32 = 86;

/// Escape to Right Shift, then Space: evdev 1 to 54 and 57. 55 is the
/// keypad's asterisk.
const SHELL_MAIN_KEYS: [u32; 55] = {
    let mut keys = [0; 55];
    let mut index = 0;
    while index < 54 {
        keys[index] = index as u32 + 1;
        index += 1;
    }
    keys[54] = 57;
    keys
};

/// Bumped whenever `install_keyboard_settings` installs a replacement keymap so
/// cached layout key tables never alias a reused keymap address.
static SHELL_KEYMAP_REVISION: AtomicU64 = AtomicU64::new(0);

/// Which key of the active layout types each character, alone, with Shift,
/// with AltGr or with both. A layout types what it shows: `a` is the key
/// right of Tab on AZERTY, `@` is AltGr with `ò` on the Italian layout.
struct ShellLayoutKeys {
    strokes: HashMap<char, ShellKeyStroke>,
}

struct CachedShellLayoutKeys {
    keymap_ptr: usize,
    keymap_revision: u64,
    layout: xkb::LayoutIndex,
    keys: ShellLayoutKeys,
}

thread_local! {
    static SHELL_LAYOUT_KEYS_CACHE: RefCell<Option<CachedShellLayoutKeys>> =
        const { RefCell::new(None) };
}

impl ShellLayoutKeys {
    fn new(keymap: &xkb::Keymap, layout: xkb::LayoutIndex) -> Self {
        let shift = 1_u32
            .checked_shl(keymap.mod_get_index(xkb::MOD_NAME_SHIFT))
            .unwrap_or(0);
        let mut levels = [(0, false, None), (shift, true, None), (0, false, None), (0, false, None)];
        let mut level_count = 2usize;
        let mut state = xkb::State::new(keymap);
        // AltGr is the right Alt key where it gives ISO_Level3_Shift, else
        // any key that does; the mask is what pressing it sets.
        const RIGHT_ALT: u32 = 100;
        let level3 = std::iter::once(RIGHT_ALT).chain(1..=255).find(|evdev| {
            keymap
                .key_get_syms_by_level(Keycode::new(evdev + XKB_KEYCODE_OFFSET), layout, 0)
                .iter()
                .any(|sym| sym.raw() == xkb::keysyms::KEY_ISO_Level3_Shift)
        });
        if let Some(evdev) = level3 {
            state.update_key(
                Keycode::new(evdev + XKB_KEYCODE_OFFSET),
                xkb::KeyDirection::Down,
            );
            let mask = state.serialize_mods(xkb::STATE_MODS_DEPRESSED);
            if mask != 0 {
                levels[2] = (mask, false, Some(evdev));
                levels[3] = (mask | shift, true, Some(evdev));
                level_count = 4;
            }
        }
        let mut strokes = HashMap::with_capacity(128);
        // Remember which keys hold plain ASCII letters on level 0. XKB layouts
        // like Italian inherit `latin`'s generic AltGr+Q = `@` alongside their
        // own AltGr+ò = `@`; preferring non-letter keys on level 3 picks the
        // layout's real key while keeping German's AltGr+Q where it is unique.
        let mut ascii_letter_keys = [false; 256];
        state.update_mask(0, 0, 0, 0, 0, layout);
        for keys in SHELL_TEXT_KEY_GROUPS {
            for &evdev in keys {
                let keycode = Keycode::new(evdev + XKB_KEYCODE_OFFSET);
                if let Some(character) = char::from_u32(state.key_get_utf32(keycode))
                    && character.is_ascii_alphabetic()
                {
                    ascii_letter_keys[evdev as usize] = true;
                }
            }
        }
        // Plain and Shift before AltGr, and within each the main keys first.
        for (group_index, level_group) in [&levels[..2], &levels[2..level_count]].into_iter().enumerate() {
            let prefer_non_letter = group_index == 1;
            for keys in SHELL_TEXT_KEY_GROUPS {
                for &(mask, shift, level3) in level_group {
                    state.update_mask(mask, 0, 0, 0, 0, layout);
                    let passes: &[bool] = if prefer_non_letter {
                        &[false, true]
                    } else {
                        &[false]
                    };
                    for &want_ascii_letter in passes {
                        for &evdev in keys {
                            if prefer_non_letter && ascii_letter_keys[evdev as usize] != want_ascii_letter {
                                continue;
                            }
                            let keycode = Keycode::new(evdev + XKB_KEYCODE_OFFSET);
                            let codepoint = state.key_get_utf32(keycode);
                            if codepoint != 0
                                && let Some(character) = char::from_u32(codepoint)
                            {
                                strokes.entry(character).or_insert(ShellKeyStroke {
                                    evdev_keycode: evdev,
                                    shift,
                                    level3,
                                });
                            }
                        }
                    }
                }
            }
        }
        Self { strokes }
    }

    fn stroke(&self, character: char) -> Option<ShellKeyStroke> {
        self.strokes.get(&character).copied()
    }
}

/// The key that types each character of `text` in the active layout, none
/// for a character it lacks.
fn shell_text_key_strokes(
    state: &mut RuntimeState,
    keyboard: &KeyboardHandle<RuntimeState>,
    text: &str,
) -> Vec<Option<ShellKeyStroke>> {
    keyboard.with_xkb_state(state, |context| {
        let xkb = context
            .xkb()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let layout = xkb.active_layout().0;
        // SAFETY: the keymap reference ends with this closure; only the
        // precomputed character table is retained across calls.
        let keymap = unsafe { xkb.keymap() };
        let keymap_ptr = keymap.get_raw_ptr() as usize;
        let keymap_revision = SHELL_KEYMAP_REVISION.load(Ordering::Acquire);
        SHELL_LAYOUT_KEYS_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            let hit = cache.as_ref().is_some_and(|entry| {
                entry.keymap_ptr == keymap_ptr
                    && entry.keymap_revision == keymap_revision
                    && entry.layout == layout
            });
            if !hit {
                *cache = Some(CachedShellLayoutKeys {
                    keymap_ptr,
                    keymap_revision,
                    layout,
                    keys: ShellLayoutKeys::new(keymap, layout),
                });
            }
            let keys = &cache.as_ref().expect("populated above").keys;
            text.chars()
                .map(|character| keys.stroke(character))
                .collect()
        })
    })
}

fn shell_named_key_stroke(
    state: &mut RuntimeState,
    keyboard: &KeyboardHandle<RuntimeState>,
    key: &str,
) -> Option<ShellKeyStroke> {
    // Keys every layout keeps in place.
    let fixed = match key {
        "Escape" => Some(1),
        "Alt" => Some(56),
        "Super" => Some(125),
        "BackSpace" | "Backspace" => Some(14),
        "Tab" => Some(15),
        "Return" | "Enter" => Some(28),
        "space" | "Space" => Some(57),
        "F1" => Some(59),
        "F2" => Some(60),
        "F3" => Some(61),
        "F4" => Some(62),
        "F5" => Some(63),
        "F6" => Some(64),
        "F7" => Some(65),
        "F8" => Some(66),
        "F9" => Some(67),
        "F10" => Some(68),
        "F11" => Some(87),
        "F12" => Some(88),
        "Home" => Some(102),
        "Up" => Some(103),
        "PageUp" => Some(104),
        "Left" => Some(105),
        "Right" => Some(106),
        "End" => Some(107),
        "Down" => Some(108),
        "PageDown" => Some(109),
        "Delete" => Some(111),
        _ => None,
    };
    if let Some(evdev_keycode) = fixed {
        return Some(ShellKeyStroke {
            evdev_keycode,
            shift: false,
            level3: None,
        });
    }
    let character = shell_key_character(key)?;
    shell_text_key_strokes(state, keyboard, character.encode_utf8(&mut [0; 4]))
        .pop()
        .flatten()
}

/// The character a shell keyboard key name types, for keys a layout places.
fn shell_key_character(key: &str) -> Option<char> {
    Some(match key {
        "comma" => ',',
        "period" => '.',
        "slash" => '/',
        "backslash" => '\\',
        "minus" => '-',
        "equal" => '=',
        "apostrophe" => '\'',
        "semicolon" => ';',
        "colon" => ':',
        "bracketleft" => '[',
        "bracketright" => ']',
        value => {
            let mut characters = value.chars();
            match (characters.next(), characters.next()) {
                (Some(character), None) => character,
                _ => return None,
            }
        }
    })
}

fn inject_shell_key_stroke(
    state: &mut RuntimeState,
    keyboard: &KeyboardHandle<RuntimeState>,
    stroke: ShellKeyStroke,
    ctrl: bool,
    time: InputTime,
) -> bool {
    const LEFT_CTRL: u32 = 29;

    let keycode = Keycode::new(stroke.evdev_keycode + XKB_KEYCODE_OFFSET);
    if keyboard.pressed_keys().contains(&keycode) {
        warn!(
            keycode = stroke.evdev_keycode,
            "ignored shell keyboard key already held by another input source"
        );
        return false;
    }

    let modifiers = keyboard.modifier_state();
    let inject_ctrl = ctrl && !modifiers.ctrl;
    let inject_shift = stroke.shift && !modifiers.shift;
    let ctrl_keycode = Keycode::new(LEFT_CTRL + XKB_KEYCODE_OFFSET);
    let shift_keycode = Keycode::new(LEFT_SHIFT + XKB_KEYCODE_OFFSET);
    let level3_keycode = stroke
        .level3
        .map(|evdev| Keycode::new(evdev + XKB_KEYCODE_OFFSET))
        .filter(|keycode| !keyboard.pressed_keys().contains(keycode));
    let mut delivered = false;
    let mut send = |state: &mut RuntimeState, keycode: Keycode, key_state: KeyState| {
        delivered |= process_keyboard_transition(state, keycode, key_state, time);
    };

    if inject_ctrl {
        send(state, ctrl_keycode, KeyState::Pressed);
    }
    if inject_shift {
        send(state, shift_keycode, KeyState::Pressed);
    }
    if let Some(level3) = level3_keycode {
        send(state, level3, KeyState::Pressed);
    }
    send(state, keycode, KeyState::Pressed);
    send(state, keycode, KeyState::Released);
    if let Some(level3) = level3_keycode {
        send(state, level3, KeyState::Released);
    }
    if inject_shift {
        send(state, shift_keycode, KeyState::Released);
    }
    if inject_ctrl {
        send(state, ctrl_keycode, KeyState::Released);
    }
    delivered
}

pub(super) fn inject_shell_key_transition(
    state: &mut RuntimeState,
    keyboard: &KeyboardHandle<RuntimeState>,
    stroke: ShellKeyStroke,
    key_state: KeyState,
    time: InputTime,
) -> bool {
    // Held modified keys require explicit modifier ownership. The OSK uses
    // this lifecycle for unmodified Backspace and to hold Alt around a key;
    // complete modified taps continue through inject_shell_key_stroke().
    if stroke.shift || stroke.level3.is_some() {
        return false;
    }
    let keycode = Keycode::new(stroke.evdev_keycode + XKB_KEYCODE_OFFSET);
    let seat_pressed = keyboard.pressed_keys().contains(&keycode);
    let accepted = {
        let frontend = state.frontend_mut();
        route_shell_key_transition(
            &mut frontend.shell_keyboard_keys,
            keycode.raw(),
            key_state,
            seat_pressed,
        )
    };
    accepted && process_keyboard_transition(state, keycode, key_state, time)
}

/// Presses the shell keyboard's Shift for the keys and taps that follow it,
/// or lets it go.
pub(super) fn hold_shell_shift(
    state: &mut RuntimeState,
    keyboard: &KeyboardHandle<RuntimeState>,
    key_state: KeyState,
    time: InputTime,
) -> bool {
    // A locked session has its keys for its own screen only.
    if state.secure_session_locked()
        && !matches!(
            keyboard.current_focus(),
            Some(super::focus::KeyboardFocusTarget::Flutter)
        )
    {
        return false;
    }
    let keycode = Keycode::new(LEFT_SHIFT + XKB_KEYCODE_OFFSET);
    let seat_pressed = keyboard.pressed_keys().contains(&keycode);
    if !route_shell_key_transition(
        &mut state.frontend_mut().shell_keyboard_keys,
        keycode.raw(),
        key_state,
        seat_pressed,
    ) {
        return false;
    }
    state.note_user_activity();
    if !intercept_native_escape(state, keycode.raw(), key_state) {
        let past_input_method = key_state == KeyState::Pressed && fcitx::takes_keys(state);
        super::input_method::input_shell_shift(
            state,
            keyboard,
            keycode,
            key_state,
            time,
            past_input_method,
        );
        synchronize_active_keyboard_layout(state, keyboard);
    }
    true
}

/// The shell keyboard holds Shift down.
pub(super) fn shell_shift_held(state: &RuntimeState) -> bool {
    state
        .frontend()
        .shell_keyboard_keys
        .contains(&(LEFT_SHIFT + XKB_KEYCODE_OFFSET))
}

/// Linux evdev `KEY_BACK`: a phone's hardware Back key. XKB names it
/// `XF86Back`, and Android, including Droidloom, maps it to `KEYCODE_BACK`.
const EVDEV_KEY_BACK: u32 = 158;

/// Delivers the system Back action to a client window as one Back key tap.
///
/// Browsers, GTK, Qt and Droidloom's Android tasks treat this key as
/// navigation back, so the action follows keyboard focus like Android's own
/// Back. A dialog of the same client that already holds the focus keeps it:
/// Back belongs to whatever the application presents on top.
pub(super) fn navigate_back(state: &mut RuntimeState, window: &smithay::desktop::Window) -> bool {
    let (keyboard, time, focused) = {
        let frontend = state.frontend();
        let keyboard = frontend.seat.get_keyboard().expect("seat has no keyboard");
        let client = frontend
            .window_root_surface(window)
            .and_then(|root| root.client())
            .map(|client| client.id());
        let focused = client.is_some()
            && keyboard.current_focus().is_some_and(|focus| {
                smithay::wayland::seat::WaylandFocus::wl_surface(&focus)
                    .and_then(|surface| surface.client())
                    .map(|client| client.id())
                    == client
            });
        (keyboard, InputTime::now(), focused)
    };
    if !focused
        && !super::window_management::activate_window(state, window, SERIAL_COUNTER.next_serial())
    {
        warn!("ignored Back for a window that cannot take keyboard focus");
        return false;
    }
    inject_shell_key_stroke(
        state,
        &keyboard,
        ShellKeyStroke {
            evdev_keycode: EVDEV_KEY_BACK,
            shift: false,
            level3: None,
        },
        false,
        time,
    )
}

/// Back for a layer surface: it takes the keyboard, as when tapped, and
/// gets the Back key.
pub(super) fn navigate_back_layer(state: &mut RuntimeState, surface: WlSurface) -> bool {
    let keyboard = state
        .frontend()
        .seat
        .get_keyboard()
        .expect("seat has no keyboard");
    let target = super::focus::KeyboardFocusTarget::Wayland(surface);
    if keyboard.current_focus().as_ref() != Some(&target) {
        super::focus::request_keyboard_focus(
            state,
            &keyboard,
            Some(target.clone()),
            SERIAL_COUNTER.next_serial(),
        );
    }
    if keyboard.current_focus().as_ref() != Some(&target) {
        warn!("ignored Back for a layer surface that cannot take keyboard focus");
        return false;
    }
    inject_shell_key_stroke(
        state,
        &keyboard,
        ShellKeyStroke {
            evdev_keycode: EVDEV_KEY_BACK,
            shift: false,
            level3: None,
        },
        false,
        InputTime::now(),
    )
}

/// Turn one shell-keyboard intent into complete virtual key lifecycles.
///
/// These transitions enter the same focus, XKB, shortcut, Flutter and Wayland
/// router as libinput keyboard events. The software keyboard is an input
/// source typing through the active layout; only text that layout cannot
/// type, and replacements of the word before the cursor, go to the focused
/// editor as input-method commits.
pub(crate) fn dispatch_shell_keyboard(
    state: &mut RuntimeState,
    command: &super::super::wire::KeyboardCommand,
) -> bool {
    let (keyboard, time) = {
        let frontend = state.frontend();
        (
            frontend.seat.get_keyboard().expect("seat has no keyboard"),
            InputTime::now(),
        )
    };
    // Do not gate the shared router on a focused Wayland surface. Flutter is a
    // first-class seat focus target, so software and physical keyboards both
    // use process_keyboard_transition() and the same seat dispatch.
    match command {
        super::super::wire::KeyboardCommand::DismissPanel { activation_serial } => {
            let frontend = state.frontend_mut();
            frontend.text_input.dismiss_panel(*activation_serial);
            true
        }
        super::super::wire::KeyboardCommand::PanelMotion {
            height,
            duration_ms,
        } => {
            let frontend = state.frontend_mut();
            frontend.set_keyboard_height(*height, *duration_ms);
            let shown =
                frontend.software_keyboard_visible() && frontend.serves_external_input_method();
            state.fcitx_keyboard.set_shown(shown);
            true
        }
        super::super::wire::KeyboardCommand::NextLayout => {
            cycle_keyboard_layout(state, true);
            true
        }
        super::super::wire::KeyboardCommand::Copy => {
            super::clipboard_io::copy_focused_selection(state)
        }
        super::super::wire::KeyboardCommand::Cut => {
            super::clipboard_io::cut_focused_selection(state)
        }
        super::super::wire::KeyboardCommand::Paste => {
            super::clipboard_io::paste_into_focused_client(state)
        }
        super::super::wire::KeyboardCommand::SelectAll => {
            super::clipboard_io::select_all_focused_client(state)
        }
        super::super::wire::KeyboardCommand::Text(text) => {
            let super_held = state.native_escape_shortcut.super_held();
            if !super_held && fcitx::takes_keys(state) {
                return fcitx::type_text(state, &keyboard, text, time);
            }
            let strokes = shell_text_key_strokes(state, &keyboard, text);
            // An editor takes any text, the layout only its own characters.
            // Level-3 (AltGr) symbols also commit as text when no external
            // input method composes the field, so clients with their own
            // physical key maps (such as Droidloom/Android) receive the exact
            // character even where XKB and the client's layout differ.
            if !super_held {
                let has_unmapped = strokes.contains(&None);
                let has_level3 = strokes
                    .iter()
                    .any(|stroke| stroke.is_some_and(|key| key.level3.is_some()));
                if (has_unmapped
                    || (has_level3 && !state.frontend().serves_external_input_method()))
                    && let Some(delivered) =
                        state.frontend_mut().commit_shell_keyboard_text(None, text)
                {
                    return delivered;
                }
            }
            inject_shell_text_strokes(state, &keyboard, text, &strokes, time)
        }
        super::super::wire::KeyboardCommand::Replace { replaced, text } => {
            let frontend = state.frontend_mut();
            match frontend.commit_shell_keyboard_text(Some(replaced), text) {
                Some(true) => true,
                Some(false) => {
                    tracing::debug!("kept the typed word: the cursor left it");
                    false
                }
                None => {
                    // No text-input, or a Wayland client without surrounding
                    // text support: erase the word with BackSpace keys and
                    // retype it, using commit_string when the active layout
                    // lacks a character or needs AltGr.
                    let Some(backspace) = shell_named_key_stroke(state, &keyboard, "BackSpace")
                    else {
                        return false;
                    };
                    for _ in replaced.chars() {
                        inject_shell_key_stroke(state, &keyboard, backspace, false, time);
                    }
                    if text.is_empty() {
                        true
                    } else {
                        let strokes = shell_text_key_strokes(state, &keyboard, text);
                        let has_unmapped = strokes.contains(&None);
                        let has_level3 = strokes
                            .iter()
                            .any(|stroke| stroke.is_some_and(|key| key.level3.is_some()));
                        if (has_unmapped
                            || (has_level3 && !state.frontend().serves_external_input_method()))
                            && let Some(delivered) =
                                state.frontend_mut().commit_shell_keyboard_text(None, text)
                        {
                            delivered
                        } else {
                            inject_shell_text_strokes(state, &keyboard, text, &strokes, time)
                        }
                    }
                }
            }
        }
        super::super::wire::KeyboardCommand::Key { key, phase, .. }
            if key == "Shift" && *phase != super::super::wire::KeyboardKeyPhase::Tap =>
        {
            let key_state = if *phase == super::super::wire::KeyboardKeyPhase::Pressed {
                KeyState::Pressed
            } else {
                KeyState::Released
            };
            hold_shell_shift(state, &keyboard, key_state, time)
        }
        super::super::wire::KeyboardCommand::Key { key, ctrl, phase } => {
            let bypass_editor = key == "Super" || state.native_escape_shortcut.super_held();
            if !bypass_editor
                && matches!(key.as_str(), "Return" | "Enter")
                && !*ctrl
                && matches!(phase, super::super::wire::KeyboardKeyPhase::Tap)
                && !keyboard.modifier_state().alt
                && let Some(delivered) = state.frontend_mut().perform_shell_keyboard_enter()
            {
                return delivered;
            }
            if !bypass_editor
                && fcitx::takes_keys(state)
                && let Some(delivered) =
                    fcitx::press_key(state, &keyboard, key, *ctrl, phase, time)
            {
                return delivered;
            }
            let Some(stroke) = shell_named_key_stroke(state, &keyboard, key) else {
                warn!(%key, "ignored unsupported shell keyboard key");
                return false;
            };
            match phase {
                super::super::wire::KeyboardKeyPhase::Tap => {
                    inject_shell_key_stroke(state, &keyboard, stroke, *ctrl, time)
                }
                super::super::wire::KeyboardKeyPhase::Pressed => {
                    inject_shell_key_transition(state, &keyboard, stroke, KeyState::Pressed, time)
                }
                super::super::wire::KeyboardKeyPhase::Released => {
                    inject_shell_key_transition(state, &keyboard, stroke, KeyState::Released, time)
                }
            }
        }
    }
}

fn inject_shell_text_strokes(
    state: &mut RuntimeState,
    keyboard: &KeyboardHandle<RuntimeState>,
    text: &str,
    strokes: &[Option<ShellKeyStroke>],
    time: InputTime,
) -> bool {
    let mut delivered = false;
    for (character, &stroke) in text.chars().zip(strokes.iter()) {
        let Some(stroke) = stroke else {
            warn!(%character, "ignored character the active keyboard layout lacks");
            continue;
        };
        delivered |= inject_shell_key_stroke(state, keyboard, stroke, false, time);
    }
    delivered
}

#[derive(Clone)]
pub(super) struct ClientInputRoute {
    window: Option<smithay::desktop::Window>,
    pub(super) layer_root: Option<WlSurface>,
    pub(super) widget_id: Option<u64>,
    pub(super) surface: WlSurface,
    region: InputWindowRegion,
    layout_index: usize,
    scene_origin: Point<f64, Logical>,
    /// Flat single-surface hit-test cache (`None` when the surface has
    /// subsurfaces, a custom multi-rect input region, or no view yet).
    fast_rect_hit: Option<FastRectHit>,
}

/// A pointer press serial that was actually delivered to a Wayland client.
///
/// Smithay exposes only the serial of its current click grab. Keeping this
/// tiny, physically-bounded list lets XDG move/resize validate a later button
/// in a multi-button grab, and preserves the atlas-routed focus used when the
/// event was delivered.
pub(super) struct ClientPointerPress {
    serial: Serial,
    button: u32,
    focus: (ClientSurface, Point<f64, Logical>),
    location: Point<f64, Logical>,
}

/// A compositor-forced pointer release remains authoritative until the user
/// deliberately clicks the same toplevel again. Clients may destroy and
/// recreate their protocol constraint after receiving `unlocked`; keying this
/// policy to the window keeps those replacement constraints inactive too.
#[derive(Debug, Default)]
pub(super) struct PointerConstraintEscape {
    released_window_id: Option<u64>,
}

impl PointerConstraintEscape {
    fn release_window(&mut self, window_id: u64) {
        self.released_window_id = Some(window_id);
    }

    fn suppresses_window(&self, window_id: u64) -> bool {
        self.released_window_id == Some(window_id)
    }

    fn resume_window(&mut self, window_id: u64) -> bool {
        if !self.suppresses_window(window_id) {
            return false;
        }
        self.released_window_id = None;
        true
    }

    pub(super) fn forget_window(&mut self, window_id: u64) {
        if self.suppresses_window(window_id) {
            self.released_window_id = None;
        }
    }

    fn reset(&mut self) {
        self.released_window_id = None;
    }
}

/// Fast-path hit resolution for flat surfaces without subsurfaces or complex
/// input regions.
///
/// Returns:
/// - `Some(Some(origin))`: fast path hit at `origin` (O(1), no tree walk)
/// - `Some(None)`: fast path definitively missed (O(1), no tree walk)
/// - `None`: ineligible for fast path; caller must fall back to
///   `under_from_surface_tree`.
#[inline]
fn resolve_fast_rect_hit(
    fast_rect_hit: Option<FastRectHit>,
    local_point: Point<f64, Logical>,
) -> Option<Option<Point<i32, Logical>>> {
    let hit = fast_rect_hit?;
    Some(hit.contains(local_point).then_some(hit.origin))
}

impl ClientInputRoute {
    fn mapped_position(&self, position: Point<f64, Logical>) -> Point<f64, Logical> {
        let scene_position = position - self.scene_origin;
        let (local_x, local_y) =
            self.region
                .rect
                .map_to(self.region.source_rect, scene_position.x, scene_position.y);
        Point::from((local_x, local_y))
    }

    fn focus_at_if_hit(
        &self,
        position: Point<f64, Logical>,
    ) -> Option<(ClientSurface, Point<f64, Logical>)> {
        let local_point = self.mapped_position(position);
        if let Some(fast_origin) = resolve_fast_rect_hit(self.fast_rect_hit, local_point) {
            let local_origin = fast_origin?;
            return Some((
                self.surface.clone().into(),
                position - local_point + local_origin.to_f64(),
            ));
        }
        let (surface, local_origin) =
            under_from_surface_tree(&self.surface, local_point, (0, 0), WindowSurfaceType::ALL)?;
        Some((
            surface.into(),
            position - local_point + local_origin.to_f64(),
        ))
    }

    fn focus_at(&self, position: Point<f64, Logical>) -> (ClientSurface, Point<f64, Logical>) {
        let local_point = self.mapped_position(position);
        if let Some(fast_origin) = resolve_fast_rect_hit(self.fast_rect_hit, local_point) {
            let local_origin = fast_origin.unwrap_or_else(|| (0, 0).into());
            return (
                self.surface.clone().into(),
                position - local_point + local_origin.to_f64(),
            );
        }
        let (surface, local_origin) =
            under_from_surface_tree(&self.surface, local_point, (0, 0), WindowSurfaceType::ALL)
                .unwrap_or_else(|| (self.surface.clone(), (0, 0).into()));
        (
            surface.into(),
            position - local_point + local_origin.to_f64(),
        )
    }

    fn touch_at(
        &self,
        position: Point<f64, Logical>,
    ) -> ((ClientSurface, Point<f64, Logical>), Point<f64, Logical>) {
        let (location, origin) = projected_touch_point(
            self.region.rect,
            self.region.source_rect,
            self.scene_origin,
            position,
        );
        let local_point = location - origin;
        if let Some(fast_origin) = resolve_fast_rect_hit(self.fast_rect_hit, local_point) {
            let local_origin = fast_origin.unwrap_or_else(|| (0, 0).into());
            return (
                (self.surface.clone().into(), origin + local_origin.to_f64()),
                location,
            );
        }
        let (surface, local_origin) =
            under_from_surface_tree(&self.surface, local_point, (0, 0), WindowSurfaceType::ALL)
                .unwrap_or_else(|| (self.surface.clone(), (0, 0).into()));
        // Smithay retains the down event's origin for the whole contact. Feed
        // it source-space motion around a fixed origin, so scaling/cropping
        // the texture does not scale input deltas or add the mobile strip.
        ((surface.into(), origin + local_origin.to_f64()), location)
    }

    fn touch_location(&self, position: Point<f64, Logical>) -> Point<f64, Logical> {
        projected_touch_point(
            self.region.rect,
            self.region.source_rect,
            self.scene_origin,
            position,
        )
        .0
    }
}

fn projected_touch_point(
    rect: super::super::wire::InputRect,
    source: super::super::wire::InputRect,
    scene_origin: Point<f64, Logical>,
    position: Point<f64, Logical>,
) -> (Point<f64, Logical>, Point<f64, Logical>) {
    let scene = position - scene_origin;
    let (x, y) = rect.map_to(source, scene.x, scene.y);
    let origin = scene_origin
        + Point::from((
            rect.x - source.x * rect.width / source.width,
            rect.y - source.y * rect.height / source.height,
        ));
    (origin + Point::from((x, y)), origin)
}

#[cfg(test)]
mod layout_key_tests {
    use super::*;

    fn keys(layout: &str) -> ShellLayoutKeys {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_names(
            &context,
            "evdev",
            "pc105",
            layout,
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .expect("the keymap compiles");
        ShellLayoutKeys::new(&keymap, 0)
    }

    fn stroke(evdev_keycode: u32, shift: bool, level3: Option<u32>) -> Option<ShellKeyStroke> {
        Some(ShellKeyStroke {
            evdev_keycode,
            shift,
            level3,
        })
    }

    #[test]
    fn each_layout_types_its_own_characters() {
        let us = keys("us");
        assert_eq!(us.stroke('a'), stroke(30, false, None));
        assert_eq!(us.stroke('A'), stroke(30, true, None));
        assert_eq!(us.stroke('1'), stroke(2, false, None));
        assert_eq!(us.stroke('@'), stroke(3, true, None));
        assert_eq!(us.stroke('è'), None);
        // Not the keypad's asterisk, nor the ISO key US reads as another.
        assert_eq!(us.stroke('*'), stroke(9, true, None));
        assert_eq!(us.stroke('<'), stroke(51, true, None));

        let azerty = keys("fr");
        assert_eq!(azerty.stroke('a'), stroke(16, false, None));
        assert_eq!(azerty.stroke('q'), stroke(30, false, None));
        assert_eq!(azerty.stroke('1'), stroke(2, true, None));
        assert_eq!(azerty.stroke('é'), stroke(3, false, None));
        assert_eq!(azerty.stroke('@'), stroke(11, false, Some(100)));
        assert_eq!(azerty.stroke('*'), stroke(43, false, None));
        assert_eq!(azerty.stroke('<'), stroke(86, false, None));

        let italian = keys("it");
        assert_eq!(italian.stroke('-'), stroke(53, false, None));
        assert_eq!(italian.stroke('è'), stroke(26, false, None));
        // Real Italian `@` is AltGr + ò (evdev 39), not inherited AltGr + Q (16).
        assert_eq!(italian.stroke('@'), stroke(39, false, Some(100)));

        let german = keys("de");
        assert_eq!(german.stroke('@'), stroke(16, false, Some(100)));

        let spanish = keys("es");
        assert_eq!(spanish.stroke('@'), stroke(3, false, Some(100)));
    }
}

#[cfg(test)]
mod touch_projection_tests {
    use super::super::super::wire::InputRect;
    use super::*;

    #[test]
    fn captured_touch_tracks_source_pixels_through_scale_crop_and_atlas_offset() {
        let scene_origin = Point::from((-1920.0, 100.0));
        let rect = InputRect {
            x: 100.0,
            y: 148.0,
            width: 600.0,
            height: 352.0,
        };
        let source = InputRect {
            x: 12.0,
            y: 48.0,
            width: 1200.0,
            height: 704.0,
        };
        let down = scene_origin + Point::from((250.0, 248.0));
        let (location, origin) = projected_touch_point(rect, source, scene_origin, down);
        assert_eq!(location - origin, Point::from((312.0, 248.0)));
        let captured_origin = origin;
        let moved = down + Point::from((30.0, 60.0));
        let (location, origin) = projected_touch_point(rect, source, scene_origin, moved);
        assert_eq!(origin, captured_origin);
        assert_eq!(location - captured_origin, Point::from((372.0, 368.0)));
        // The second contact uses the same source coordinate system, even
        // while Smithay retains the first contact's down origin.
        let (second, second_origin) = projected_touch_point(
            rect,
            source,
            scene_origin,
            down + Point::from((100.0, 20.0)),
        );
        assert_eq!(second_origin, captured_origin);
        assert_eq!(second - captured_origin, Point::from((512.0, 288.0)));
    }

    #[test]
    fn fast_rect_hit_resolves_flat_hits_misses_and_signals_fallback() {
        let hit = FastRectHit {
            origin: Point::from((5, 10)),
            rect: Rectangle::from_size((200, 100).into()),
        };
        assert_eq!(
            resolve_fast_rect_hit(Some(hit), Point::from((5.0, 10.0))),
            Some(Some(Point::from((5, 10))))
        );
        assert_eq!(
            resolve_fast_rect_hit(Some(hit), Point::from((204.5, 109.5))),
            Some(Some(Point::from((5, 10))))
        );
        assert_eq!(
            resolve_fast_rect_hit(Some(hit), Point::from((205.0, 10.0))),
            Some(None)
        );
        assert_eq!(
            resolve_fast_rect_hit(Some(hit), Point::from((4.9, 10.0))),
            Some(None)
        );
        // Subsurface / custom non-rect input region sets fast_rect_hit = None -> fallback.
        assert_eq!(resolve_fast_rect_hit(None, Point::from((50.0, 50.0))), None);
    }
}

impl WaylandFrontend {
    fn sync_cached_route_fast_rect_hit(&mut self, surface: &WlSurface, hit: Option<FastRectHit>) {
        if let Some(route) = self.client_input_route_cache.as_mut()
            && &route.surface == surface
        {
            route.fast_rect_hit = hit;
        }
        if let Some(route) = self.client_pointer_capture.as_mut()
            && &route.surface == surface
        {
            route.fast_rect_hit = hit;
        }
        for route in self.client_touch_routes.values_mut() {
            if &route.surface == surface {
                route.fast_rect_hit = hit;
            }
        }
    }

    /// Invalidates cached flat hit rects on `ancestor` and any higher parents
    /// when a subsurface child commits or is detached.
    pub(super) fn invalidate_ancestor_fast_rect_hits(&mut self, ancestor: &WlSurface) {
        let mut current = Some(ancestor.clone());
        while let Some(surface) = current {
            self.surfaces.set_fast_rect_hit(surface.id(), None);
            self.sync_cached_route_fast_rect_hit(&surface, None);
            current = get_parent(&surface);
        }
    }

    /// Recomputes the flat rect hit-test cache after `surface` commits and
    /// clears any cached fast rect on parent surfaces that now hold children.
    pub(super) fn refresh_surface_fast_rect_hit(&mut self, surface: &WlSurface) {
        let hit = FastRectHit::compute_for_surface(surface);
        self.surfaces.set_fast_rect_hit(surface.id(), hit);
        self.sync_cached_route_fast_rect_hit(surface, hit);
        if let Some(parent) = get_parent(surface) {
            self.invalidate_ancestor_fast_rect_hits(&parent);
        }
    }
    #[cfg(feature = "xwayland")]
    pub(super) fn invalidate_window_input_routes(&mut self, window: &smithay::desktop::Window) {
        if self
            .client_input_route_cache
            .as_ref()
            .is_some_and(|route| route.window.as_ref() == Some(window))
        {
            self.client_input_route_cache = None;
        }
        if self
            .client_pointer_capture
            .as_ref()
            .is_some_and(|route| route.window.as_ref() == Some(window))
        {
            self.client_pointer_capture = None;
            self.client_pointer_buttons.clear();
            self.client_pointer_presses.clear();
        }
        self.client_touch_routes
            .retain(|_, route| route.window.as_ref() != Some(window));
    }

    fn window_id_for_input_surface(&self, surface: &WlSurface) -> Option<u64> {
        let root = self
            .owning_toplevel_surface(surface)
            .or_else(|| self.layer_root_surface(surface).map(|(root, _)| root))?;
        self.surface_id(&root)
    }

    pub(super) fn pointer_constraint_released_for_surface(&self, surface: &WlSurface) -> bool {
        if self.pointer_constraint_escape.released_window_id.is_none() {
            return false;
        }
        self.window_id_for_input_surface(surface)
            .is_some_and(|window_id| self.pointer_constraint_escape.suppresses_window(window_id))
    }

    fn resume_pointer_constraint_for_route(&mut self, route: &ClientInputRoute) -> bool {
        self.pointer_constraint_escape
            .resume_window(route.region.window_id)
    }

    fn remember_client_pointer_press(
        &mut self,
        route: &ClientInputRoute,
        serial: Serial,
        button: u32,
    ) {
        self.client_pointer_presses
            .retain(|press| press.button != button && press.serial != serial);
        if self.client_pointer_presses.len() == MAX_CLIENT_POINTER_PRESSES {
            self.client_pointer_presses.remove(0);
        }
        self.client_pointer_presses.push(ClientPointerPress {
            serial,
            button,
            focus: route.focus_at(self.pointer_location),
            location: self.pointer_location,
        });
    }

    fn forget_client_pointer_button(&mut self, button: u32) {
        self.client_pointer_presses
            .retain(|press| press.button != button);
    }

    pub(super) fn take_client_pointer_press(
        &mut self,
        surface: &WlSurface,
        serial: Serial,
    ) -> Option<GrabStartData<RuntimeState>> {
        let index = self.client_pointer_presses.iter().position(|press| {
            press.serial == serial && press.focus.0.id().same_client_as(&surface.id())
        })?;
        let press = self.client_pointer_presses.remove(index);
        Some(GrabStartData {
            focus: Some(press.focus),
            button: press.button,
            location: press.location,
        })
    }
}

/// What a client holds its own title bar or border with when it asks for its
/// window to be moved or resized.
pub(super) enum WindowPress {
    Pointer(GrabStartData<RuntimeState>),
    Touch(ClientTouchPress),
}

impl WindowPress {
    /// The press `serial` names, while the client of `surface` holds it.
    pub(super) fn from_serial(
        state: &mut RuntimeState,
        seat: &Seat<RuntimeState>,
        surface: &WlSurface,
        serial: Serial,
    ) -> Option<Self> {
        state
            .frontend_mut()
            .take_client_pointer_press(surface, serial)
            .or_else(|| checked_pointer_grab(seat, surface, serial))
            .map(Self::Pointer)
            .or_else(|| {
                client_touch_press(state, |press, route| {
                    press.serial == serial
                        && route.window.is_some()
                        && route.surface.id().same_client_as(&surface.id())
                })
                .map(Self::Touch)
            })
    }

    /// The press an X11 client means, which it does not name: the button that
    /// holds the pointer, or failing that a finger on `window` itself.
    #[cfg(feature = "xwayland")]
    pub(super) fn on_window(
        state: &RuntimeState,
        window: &smithay::desktop::Window,
    ) -> Option<Self> {
        state
            .frontend()
            .seat
            .get_pointer()?
            .grab_start_data()
            .map(Self::Pointer)
            .or_else(|| {
                client_touch_press(state, |_, route| route.window.as_ref() == Some(window))
                    .map(Self::Touch)
            })
    }

    pub(super) fn location(&self) -> Point<f64, Logical> {
        match self {
            Self::Pointer(start_data) => start_data.location,
            Self::Touch(press) => press.location,
        }
    }

    /// Starts the grab `grab` makes from this press.
    pub(super) fn start_grab<G>(
        self,
        state: &mut RuntimeState,
        serial: Serial,
        grab: impl FnOnce(GrabStartData<RuntimeState>) -> G,
    ) where
        G: PointerGrab<RuntimeState> + 'static,
    {
        match self {
            Self::Pointer(start_data) => {
                let pointer = state
                    .frontend()
                    .seat
                    .get_pointer()
                    .expect("seat has no pointer");
                pointer.set_grab(state, grab(start_data), serial, Focus::Clear);
            }
            Self::Touch(press) => {
                let start_data = GrabStartData {
                    focus: None,
                    button: BTN_LEFT,
                    location: press.location,
                };
                flutter_route::start_client_touch_grab(state, press, grab(start_data));
            }
        }
    }
}

/// The finger on a client that `accept` takes, unless the session is locked or
/// something else holds the pointer a window grab runs on.
fn client_touch_press(
    state: &RuntimeState,
    accept: impl Fn(&ClientTouchPress, &ClientInputRoute) -> bool,
) -> Option<ClientTouchPress> {
    let frontend = state.frontend();
    if state.secure_session_locked()
        || frontend.clipboard_drag_active
        || frontend.client_drag_active
        || frontend.shell_window_grab_active
        || frontend.seat.get_pointer()?.is_grabbed()
    {
        return None;
    }
    held_touch_press(
        &frontend.client_touch_presses,
        &frontend.client_touch_routes,
        accept,
    )
}

/// The press `accept` takes among those whose finger is still routed.
fn held_touch_press<R>(
    presses: &HashMap<i32, ClientTouchPress>,
    routes: &HashMap<i32, R>,
    accept: impl Fn(&ClientTouchPress, &R) -> bool,
) -> Option<ClientTouchPress> {
    routes.iter().find_map(|(slot, route)| {
        presses
            .get(slot)
            .copied()
            .filter(|press| accept(press, route))
    })
}

#[cfg(test)]
mod held_touch_press_tests {
    use super::*;

    const APP: &str = "app";
    const OTHER: &str = "other";

    fn press(slot: i32, serial: u32) -> (i32, ClientTouchPress) {
        let press = ClientTouchPress {
            slot,
            serial: serial.into(),
            time: InputTime::from_micros(0),
            location: Point::from((f64::from(slot), 0.0)),
        };
        (slot, press)
    }

    fn slot_of(
        presses: &HashMap<i32, ClientTouchPress>,
        routes: &HashMap<i32, &str>,
        client: &str,
        serial: u32,
    ) -> Option<i32> {
        held_touch_press(presses, routes, |press, route| {
            press.serial == serial.into() && *route == client
        })
        .map(|press| press.slot)
    }

    #[test]
    fn the_serial_picks_the_finger_of_the_client_that_got_it() {
        let presses = HashMap::from([press(0, 10), press(1, 11)]);
        let routes = HashMap::from([(0, APP), (1, OTHER)]);
        assert_eq!(slot_of(&presses, &routes, APP, 10), Some(0));
        assert_eq!(slot_of(&presses, &routes, OTHER, 11), Some(1));
        assert_eq!(slot_of(&presses, &routes, APP, 11), None);
        assert_eq!(slot_of(&presses, &routes, APP, 9), None);
    }

    #[test]
    fn a_lifted_finger_moves_nothing() {
        let presses = HashMap::from([press(0, 10)]);
        assert_eq!(slot_of(&presses, &HashMap::new(), APP, 10), None);
    }

    #[test]
    fn a_new_finger_in_the_slot_retires_the_old_serial() {
        let mut presses = HashMap::from([press(0, 10)]);
        presses.extend([press(0, 12)]);
        let routes = HashMap::from([(0, APP)]);
        assert_eq!(slot_of(&presses, &routes, APP, 10), None);
        assert_eq!(slot_of(&presses, &routes, APP, 12), Some(0));
    }
}

enum InputTarget {
    Flutter,
    Client(ClientInputRoute),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SuperPointerAction {
    Move,
    Resize,
}

fn super_pointer_action(logo: bool, button: u32) -> Option<SuperPointerAction> {
    if !logo {
        return None;
    }
    match button {
        BTN_LEFT => Some(SuperPointerAction::Move),
        BTN_RIGHT => Some(SuperPointerAction::Resize),
        _ => None,
    }
}

fn resize_edge_for_geometry(
    pointer: Point<f64, Logical>,
    geometry: Rectangle<i32, Logical>,
) -> xdg_toplevel::ResizeEdge {
    let midpoint_x = f64::from(geometry.loc.x) + f64::from(geometry.size.w) / 2.0;
    let midpoint_y = f64::from(geometry.loc.y) + f64::from(geometry.size.h) / 2.0;
    match (pointer.x < midpoint_x, pointer.y < midpoint_y) {
        (true, true) => xdg_toplevel::ResizeEdge::TopLeft,
        (true, false) => xdg_toplevel::ResizeEdge::BottomLeft,
        (false, true) => xdg_toplevel::ResizeEdge::TopRight,
        (false, false) => xdg_toplevel::ResizeEdge::BottomRight,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RoutedPointerTarget {
    Flutter,
    Client(u64),
}

pub(super) struct PointerMotionTarget {
    routed: RoutedPointerTarget,
    focus: Option<(ClientSurface, Point<f64, Logical>)>,
}

impl PointerMotionTarget {
    pub(super) const FLUTTER: Self = Self {
        routed: RoutedPointerTarget::Flutter,
        focus: None,
    };

    pub(super) fn client(route: &ClientInputRoute, position: Point<f64, Logical>) -> Self {
        Self::client_with_focus(route, route.focus_at(position))
    }

    pub(super) fn client_with_focus(
        route: &ClientInputRoute,
        focus: (ClientSurface, Point<f64, Logical>),
    ) -> Self {
        Self {
            routed: RoutedPointerTarget::Client(route.region.surface_id),
            focus: Some(focus),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct InputDeviceReset {
    keyboard: bool,
    pointer: bool,
    touch: bool,
}

impl InputDeviceReset {
    const ALL: Self = Self {
        keyboard: true,
        pointer: true,
        touch: true,
    };

    const fn any(self) -> bool {
        self.keyboard || self.pointer || self.touch
    }
}

fn retired_key_consumes_transition(
    retired: &mut HashSet<u32>,
    keycode: u32,
    state: KeyState,
) -> bool {
    match state {
        KeyState::Pressed => retired.contains(&keycode),
        KeyState::Released => retired.remove(&keycode),
    }
}

fn retired_pointer_button_consumes_transition(
    retired: &mut HashSet<u32>,
    button: u32,
    state: ButtonState,
) -> bool {
    match state {
        ButtonState::Pressed => retired.contains(&button),
        ButtonState::Released => retired.remove(&button),
    }
}

fn update_pressed_buttons(buttons: &mut HashSet<u32>, button: u32, state: ButtonState) {
    match state {
        ButtonState::Pressed => {
            buttons.insert(button);
        }
        ButtonState::Released => {
            buttons.remove(&button);
        }
    }
}

pub(super) fn retire_flutter_generation_keys(
    active: &mut HashSet<u32>,
    retired: &mut HashSet<u32>,
) {
    retired.extend(active.drain());
}

fn route_shell_key_transition(
    held: &mut HashSet<u32>,
    keycode: u32,
    state: KeyState,
    seat_pressed: bool,
) -> bool {
    match state {
        KeyState::Pressed => !seat_pressed && held.insert(keycode),
        KeyState::Released => held.remove(&keycode),
    }
}

fn region_accepts_input(region: &InputWindowRegion, position: Point<f64, Logical>) -> bool {
    region.rect.contains(position.x, position.y)
        && region.visible()
        && region.hit_test_enabled()
        && region.window_id == region.object_id
}

fn software_keyboard_owns_touch(
    layout: Option<&InputLayoutSnapshot>,
    scene_position: Point<f64, Logical>,
) -> bool {
    layout.is_some_and(|layout| {
        layout
            .software_keyboard_regions
            .iter()
            .any(|region| region.contains(scene_position.x, scene_position.y))
    })
}

impl WaylandFrontend {
    fn client_input_route_is_live(&self, route: &ClientInputRoute) -> bool {
        // Window unmap paths invalidate their cached routes explicitly. The
        // stable surface map is therefore the only lifecycle check needed at
        // input frequency; avoiding Space's element lookup keeps a cache hit
        // independent of the number of windows.
        self.surfaces_by_id
            .get(&route.region.surface_id)
            .is_some_and(|surface| surface == &route.surface)
            && (route.window.is_some()
                || route.layer_root.as_ref().is_some_and(|expected| {
                    self.layer_root_surface(&route.surface)
                        .is_some_and(|(current, _)| current == *expected)
                })
                || route.widget_id.is_some_and(|expected| {
                    self.widgets.widget_id_for_surface(&route.surface) == Some(expected)
                })
                || self.input_method.owns_popup_surface(&route.surface))
    }

    pub(super) fn input_route(
        &mut self,
        position: Point<f64, Logical>,
    ) -> Option<&ClientInputRoute> {
        self.input_route_with_focus(position).map(|(route, _)| route)
    }

    pub(super) fn input_route_with_focus(
        &mut self,
        position: Point<f64, Logical>,
    ) -> Option<(&ClientInputRoute, Option<(ClientSurface, Point<f64, Logical>)>)> {
        let layout = self.input_layout.as_ref()?;
        let scene_position = position - self.atlas_origin;
        if layout.exclusive_shell()
            || layout
                .shell_regions
                .iter()
                .any(|region| region.contains(scene_position.x, scene_position.y))
        {
            return None;
        }

        // Pointer samples commonly arrive much faster than Flutter layout
        // snapshots. Reuse the fully validated route while it remains the
        // topmost candidate instead of walking Space and the surface tree at
        // input frequency. Regions preceding it still need a cheap geometry
        // check because windows are ordered front-to-back and may overlap,
        // including local Flutter windows sitting above it.
        let cached_focus = self.client_input_route_cache.as_ref().and_then(|route| {
            if !region_accepts_input(&route.region, scene_position) {
                return None;
            }
            let higher_hit = layout
                .windows
                .get(..route.layout_index)
                .is_none_or(|higher_regions| {
                    higher_regions
                        .iter()
                        .any(|region| region_accepts_input(region, scene_position))
                });
            if higher_hit || !self.client_input_route_is_live(route) {
                return None;
            }
            route.focus_at_if_hit(position)
        });
        if let Some(focus) = cached_focus {
            return self
                .client_input_route_cache
                .as_ref()
                .map(|route| (route, Some(focus)));
        }

        let mut hit_local_window = false;
        let mut resolved = None;
        for (layout_index, region) in layout.windows.iter().enumerate() {
            if !region_accepts_input(region, scene_position) {
                continue;
            }
            // Local Flutter windows participate in the same front-to-back
            // window region list as client surfaces. They intentionally have
            // no Smithay input target: once the topmost hit is local, stop
            // traversal so a covered Wayland client cannot receive the event
            // through it.
            if self.local_windows.contains(region.window_id) {
                hit_local_window = true;
                break;
            }
            let Some(surface) = self.surfaces_by_id.get(&region.surface_id).cloned() else {
                continue;
            };
            let fast_rect_hit = self.surfaces.fast_rect_hit(&surface.id());
            if self.input_method.owns_popup_surface(&surface) {
                resolved = Some((
                    ClientInputRoute {
                        window: None,
                        layer_root: None,
                        widget_id: None,
                        surface,
                        region: *region,
                        layout_index,
                        scene_origin: self.atlas_origin,
                        fast_rect_hit,
                    },
                    None,
                ));
                break;
            }
            if let Some((layer_root, _)) = self.layer_root_surface(&surface) {
                if self.surface_id(&layer_root) != Some(region.window_id) {
                    continue;
                }
                let route = ClientInputRoute {
                    window: None,
                    layer_root: Some(layer_root),
                    widget_id: None,
                    surface,
                    region: *region,
                    layout_index,
                    scene_origin: self.atlas_origin,
                    fast_rect_hit,
                };
                let Some(focus) = route.focus_at_if_hit(position) else {
                    continue;
                };
                resolved = Some((route, Some(focus)));
                break;
            }
            if let Some(widget_id) = self.widgets.widget_id_for_surface(&surface) {
                if widget_id != region.window_id {
                    continue;
                }
                let route = ClientInputRoute {
                    window: None,
                    layer_root: None,
                    widget_id: Some(widget_id),
                    surface,
                    region: *region,
                    layout_index,
                    scene_origin: self.atlas_origin,
                    fast_rect_hit,
                };
                let Some(focus) = route.focus_at_if_hit(position) else {
                    continue;
                };
                resolved = Some((route, Some(focus)));
                break;
            }
            let Some(window) = self.window_for_id(region.window_id) else {
                continue;
            };
            let Some(root_surface) = self.window_root_surface(&window) else {
                continue;
            };
            if self.owning_toplevel_surface(&surface).as_ref() != Some(&root_surface) {
                continue;
            }
            let route = ClientInputRoute {
                window: Some(window),
                layer_root: None,
                widget_id: None,
                surface,
                region: *region,
                layout_index,
                scene_origin: self.atlas_origin,
                fast_rect_hit,
            };
            let Some(focus) = route.focus_at_if_hit(position) else {
                continue;
            };
            resolved = Some((route, Some(focus)));
            break;
        }

        if hit_local_window {
            self.client_input_route_cache = None;
            return None;
        }

        if let Some((route, focus)) = resolved {
            self.client_input_route_cache = Some(route);
            return self
                .client_input_route_cache
                .as_ref()
                .map(|route| (route, focus));
        }

        None
    }

    fn local_flutter_window_region_at(
        &self,
        position: Point<f64, Logical>,
    ) -> Option<InputWindowRegion> {
        let layout = self.input_layout.as_ref()?;
        let scene_position = position - self.atlas_origin;
        if layout.exclusive_shell()
            || layout
                .shell_regions
                .iter()
                .any(|region| region.contains(scene_position.x, scene_position.y))
        {
            return None;
        }
        layout
            .windows
            .iter()
            .find(|region| region_accepts_input(region, scene_position))
            .copied()
            .filter(|region| self.local_windows.contains(region.window_id))
    }

    fn touch_window_target_for_region(
        &self,
        region: &InputWindowRegion,
        scene_position: Point<f64, Logical>,
        window: Option<&smithay::desktop::Window>,
    ) -> Option<TouchWindowTarget> {
        let geometry = if let Some(window) = window {
            let geometry = self.window_geometry_target(window);
            super::super::wire::WindowGeometry {
                x: f64::from(geometry.loc.x),
                y: f64::from(geometry.loc.y),
                width: f64::from(geometry.size.w),
                height: f64::from(geometry.size.h),
            }
        } else if self.local_windows.contains(region.window_id) {
            self.local_flutter_window_geometry(region.window_id)?
        } else {
            return None;
        };
        Some(TouchWindowTarget {
            window_id: region.window_id,
            geometry,
            in_gesture_strip: scene_position.y
                >= region.rect.y + region.rect.height
                    - WINDOW_TOUCH_STRIP_HEIGHT.min(region.rect.height),
            in_move_corner: {
                let corner_width = WINDOW_TOUCH_CORNER_SIZE.min(region.rect.width * 0.5);
                let corner_height = WINDOW_TOUCH_CORNER_SIZE.min(region.rect.height * 0.5);
                let on_horizontal_edge = scene_position.x < region.rect.x + corner_width
                    || scene_position.x >= region.rect.x + region.rect.width - corner_width;
                let on_vertical_edge = scene_position.y < region.rect.y + corner_height
                    || scene_position.y >= region.rect.y + region.rect.height - corner_height;
                on_horizontal_edge && on_vertical_edge
            },
            geometry_locked: region.geometry_locked(),
        })
    }

    fn touch_down_hit_test(
        &mut self,
        position: Point<f64, Logical>,
    ) -> (Option<TouchWindowTarget>, InputTarget) {
        let Some(layout) = self.input_layout.as_ref() else {
            return (None, InputTarget::Flutter);
        };
        let scene_position = position - self.atlas_origin;
        if layout.exclusive_shell()
            || layout
                .shell_regions
                .iter()
                .any(|region| region.contains(scene_position.x, scene_position.y))
        {
            return (None, InputTarget::Flutter);
        }

        let mut first_region_seen = false;
        let mut touch_target = None;
        let mut hit_local_window = false;
        let mut resolved = None;
        for (layout_index, region) in layout.windows.iter().enumerate() {
            if !region_accepts_input(region, scene_position) {
                continue;
            }
            if self.local_windows.contains(region.window_id) {
                if !first_region_seen {
                    touch_target =
                        self.touch_window_target_for_region(region, scene_position, None);
                }
                hit_local_window = true;
                break;
            }
            let window = self.window_for_id(region.window_id);
            if !first_region_seen {
                first_region_seen = true;
                touch_target = window.as_ref().and_then(|window| {
                    self.touch_window_target_for_region(region, scene_position, Some(window))
                });
            }
            let Some(surface) = self.surfaces_by_id.get(&region.surface_id).cloned() else {
                continue;
            };
            let fast_rect_hit = self.surfaces.fast_rect_hit(&surface.id());
            if self.input_method.owns_popup_surface(&surface) {
                resolved = Some(ClientInputRoute {
                    window: None,
                    layer_root: None,
                    widget_id: None,
                    surface,
                    region: *region,
                    layout_index,
                    scene_origin: self.atlas_origin,
                    fast_rect_hit,
                });
                break;
            }
            if let Some((layer_root, _)) = self.layer_root_surface(&surface) {
                if self.surface_id(&layer_root) != Some(region.window_id) {
                    continue;
                }
                let route = ClientInputRoute {
                    window: None,
                    layer_root: Some(layer_root),
                    widget_id: None,
                    surface,
                    region: *region,
                    layout_index,
                    scene_origin: self.atlas_origin,
                    fast_rect_hit,
                };
                if route.focus_at_if_hit(position).is_none() {
                    continue;
                }
                resolved = Some(route);
                break;
            }
            if let Some(widget_id) = self.widgets.widget_id_for_surface(&surface) {
                if widget_id != region.window_id {
                    continue;
                }
                let route = ClientInputRoute {
                    window: None,
                    layer_root: None,
                    widget_id: Some(widget_id),
                    surface,
                    region: *region,
                    layout_index,
                    scene_origin: self.atlas_origin,
                    fast_rect_hit,
                };
                if route.focus_at_if_hit(position).is_none() {
                    continue;
                }
                resolved = Some(route);
                break;
            }
            let Some(window) = window else {
                continue;
            };
            let Some(root_surface) = self.window_root_surface(&window) else {
                continue;
            };
            if self.owning_toplevel_surface(&surface).as_ref() != Some(&root_surface) {
                continue;
            }
            let route = ClientInputRoute {
                window: Some(window),
                layer_root: None,
                widget_id: None,
                surface,
                region: *region,
                layout_index,
                scene_origin: self.atlas_origin,
                fast_rect_hit,
            };
            if route.focus_at_if_hit(position).is_none() {
                continue;
            }
            resolved = Some(route);
            break;
        }

        if hit_local_window {
            self.client_input_route_cache = None;
            return (touch_target, InputTarget::Flutter);
        }
        if let Some(route) = resolved {
            self.client_input_route_cache = Some(route.clone());
            return (touch_target, InputTarget::Client(route));
        }
        (touch_target, InputTarget::Flutter)
    }

    fn input_target(&mut self, position: Point<f64, Logical>) -> InputTarget {
        self.input_route(position)
            .cloned()
            .map_or(InputTarget::Flutter, InputTarget::Client)
    }

    /// While the phone is locked, only the window shown over the lock screen
    /// takes input; everything else goes to the lock screen.
    fn locked_input_target(&mut self, position: Point<f64, Logical>) -> InputTarget {
        match self.input_target(position) {
            InputTarget::Client(route)
                if route
                    .window
                    .as_ref()
                    .is_some_and(|window| self.window_over_lock(window)) =>
            {
                InputTarget::Client(route)
            }
            _ => InputTarget::Flutter,
        }
    }

    pub(super) fn pointer_motion_target(
        &mut self,
        position: Point<f64, Logical>,
    ) -> PointerMotionTarget {
        self.input_route_with_focus(position)
            .map_or(PointerMotionTarget::FLUTTER, |(route, focus)| {
                let focus = focus.unwrap_or_else(|| route.focus_at(position));
                PointerMotionTarget::client_with_focus(route, focus)
            })
    }
}

pub(in super::super) fn init_libinput(
    event_loop: &mut EventLoop<'static, RuntimeState>,
    session: LibSeatSession,
    seat_name: &str,
) -> Result<Libinput, Box<dyn Error>> {
    let mut context =
        Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.into());
    context
        .udev_assign_seat(seat_name)
        .map_err(|()| "libinput could not assign the active seat")?;
    // Libinput's context survives a libseat pause, but its device descriptors
    // do not. Keep one reference beside the event source so the session
    // lifecycle can suspend the old descriptors and reopen them on activation.
    let lifecycle_context = context.clone();
    let backend = LibinputBatchSource::new(context);
    let mut had_user_activity = false;
    event_loop
        .handle()
        .insert_source(backend, move |event, batch, state| {
            match event {
                InputBatchEvent::Input(event) => {
                    batch.flush_clients |=
                        process_input_event(state, event, &mut had_user_activity);
                }
                InputBatchEvent::PointerMotion(motion) => {
                    had_user_activity = true;
                    batch.flush_clients |= flutter_route::route_relative_pointer_motion(
                        state,
                        motion.delta,
                        motion.delta_unaccel,
                        motion.time,
                    );
                }
                // libinput is independent from the Wayland client socket
                // source. Flush after Smithay has drained the complete batch:
                // clients still observe input immediately, while a burst of
                // samples costs one non-blocking socket flush instead of one
                // syscall per event.
                InputBatchEvent::Complete => {
                    if std::mem::take(&mut had_user_activity) {
                        state.note_user_activity();
                    }
                    if batch.flush_clients
                        && let Some(frontend) = state.wayland.as_mut()
                        && let Err(error) = frontend.display_handle.flush_clients()
                    {
                        warn!(%error, "could not flush Wayland clients after native input batch");
                    }
                }
            }
        })?;
    Ok(lifecycle_context)
}

impl WaylandFrontend {
    pub(in super::super) fn suspend_input_session(&mut self) {
        self.libinput.suspend();
    }

    pub(in super::super) fn resume_input_session(&mut self) -> Result<(), &'static str> {
        self.input_rescan.request();
        self.libinput
            .resume()
            .map_err(|()| "libinput rejected session resume")
    }
}

/// KEY_VOLUMEDOWN and KEY_VOLUMEUP with the XKB offset.
const VOLUME_KEYS: [u32; 2] = [114 + 8, 115 + 8];

/// Whether the mobile shell's phone panel is dark. Only the power button and
/// KEY_WAKEUP light it then: volume keys and shoulder triggers brushed in a
/// pocket must not.
pub(super) fn phone_panel_dark(state: &RuntimeState) -> bool {
    state
        .wayland
        .as_ref()
        .and_then(|frontend| frontend.phone_output())
        .is_some_and(|output| !state.output_lit(output.id, output.powered))
}

/// Whether the mobile shell's phone panel is lit for its user: neither dark,
/// nor on its way there, nor showing the always-on picture.
pub(in super::super) fn phone_screen_on(state: &RuntimeState) -> bool {
    !phone_panel_dark(state)
        && state
            .wayland
            .as_ref()
            .and_then(|frontend| frontend.phone_output())
            .is_none_or(|output| {
                !state.ambient_display.covers(output.id)
                    && !state.ambient_display.turning_off(output.id)
            })
}

fn process_keyboard_transition(
    state: &mut RuntimeState,
    keycode: Keycode,
    key_state: KeyState,
    time: InputTime,
) -> bool {
    // A volume key on a dark phone still changes the volume, as for music
    // in a pocket, but it is no activity: it lights nothing.
    if !(VOLUME_KEYS.contains(&keycode.raw()) && phone_panel_dark(state)) {
        state.note_user_activity();
    }
    if intercept_native_escape(state, keycode.raw(), key_state) {
        return true;
    }
    if !state.secure_session_locked() {
        focus_exclusive_layer_for_keyboard_event(state);
    }
    process_flutter_keyboard_transition(state, keycode, key_state, time)
}

fn focus_exclusive_layer_for_keyboard_event(state: &mut RuntimeState) {
    let Some((keyboard, focus)) = state.wayland.as_ref().and_then(|frontend| {
        if frontend.text_input.shell_captures_keyboard() {
            return None;
        }
        Some((
            frontend.seat.get_keyboard()?,
            frontend.exclusive_layer_keyboard_focus()?,
        ))
    }) else {
        return;
    };
    if keyboard.current_focus().as_ref() != Some(&focus) {
        super::focus::request_keyboard_focus(
            state,
            &keyboard,
            Some(focus),
            SERIAL_COUNTER.next_serial(),
        );
    }
}

fn configure_touchpad_device(
    device: &mut LibinputDevice,
    settings: &TouchpadSettings,
) -> Result<(), String> {
    let finger_count = device.config_tap_finger_count();
    if finger_count > 0 {
        if let Err(error) = device.config_tap_set_button_map(TapButtonMap::LeftRightMiddle) {
            // Keep tap-to-click usable if a device rejects explicit remapping;
            // libinput's normal default is the same left/right/middle order.
            warn!(
                ?error,
                device = %device.name(),
                "could not configure multi-finger tap button mapping"
            );
        }

        device
            .config_tap_set_enabled(settings.tap_to_click_enabled)
            .map_err(|error| {
                format!(
                    "could not set tap-to-click on {} to {}: {error:?}",
                    device.name(),
                    settings.tap_to_click_enabled
                )
            })?;
    }

    let natural_scroll_supported = device.config_scroll_has_natural_scroll();
    if natural_scroll_supported {
        device
            .config_scroll_set_natural_scroll_enabled(settings.natural_scroll_enabled)
            .map_err(|error| {
                format!(
                    "could not set natural scrolling on {} to {}: {error:?}",
                    device.name(),
                    settings.natural_scroll_enabled
                )
            })?;
    }

    info!(
        device = %device.name(),
        finger_count,
        tap_to_click_enabled = settings.tap_to_click_enabled,
        natural_scroll_enabled = settings.natural_scroll_enabled,
        natural_scroll_supported,
        two_finger_right_click = finger_count >= 2,
        "configured touchpad"
    );
    Ok(())
}

fn is_touchpad_device(device: &LibinputDevice) -> bool {
    // SAFETY: this device came from the same udev-backed libinput context used
    // to construct the event source, as required by input::Device::udev_device.
    let udev_marks_touchpad = unsafe { device.udev_device() }.and_then(|device| {
        device
            .property_value("ID_INPUT_TOUCHPAD")
            .map(|value| value == OsStr::new("1"))
    });
    udev_marks_touchpad.unwrap_or_else(|| device.config_tap_finger_count() > 0)
}

fn is_mouse_device(device: &LibinputDevice) -> bool {
    // Do not infer this from pointer capability alone: touchpads expose the
    // same capability and have an independently configurable input model.
    let udev_marks_mouse = unsafe { device.udev_device() }.and_then(|device| {
        device
            .property_value("ID_INPUT_MOUSE")
            .map(|value| value == OsStr::new("1"))
    });
    udev_marks_mouse.unwrap_or(false) && device.config_accel_is_available()
}

fn configure_mouse_device(
    device: &mut LibinputDevice,
    settings: &MouseSettings,
) -> Result<(), String> {
    device
        .config_accel_set_speed(settings.speed)
        .map_err(|error| {
            format!(
                "could not set pointer speed on {} to {}: {error:?}",
                device.name(),
                settings.speed
            )
        })?;
    let profile = if settings.acceleration_enabled {
        AccelProfile::Adaptive
    } else {
        AccelProfile::Flat
    };
    device.config_accel_set_profile(profile).map_err(|error| {
        format!(
            "could not set pointer acceleration on {} to {profile:?}: {error:?}",
            device.name()
        )
    })?;
    let natural_scroll_supported = device.config_scroll_has_natural_scroll();
    if natural_scroll_supported {
        device
            .config_scroll_set_natural_scroll_enabled(settings.natural_scroll_enabled)
            .map_err(|error| {
                format!(
                    "could not set wheel natural scrolling on {} to {}: {error:?}",
                    device.name(),
                    settings.natural_scroll_enabled
                )
            })?;
    }
    info!(
        device = %device.name(),
        speed = settings.speed,
        ?profile,
        natural_scroll_enabled = settings.natural_scroll_enabled,
        natural_scroll_supported,
        "configured mouse"
    );
    Ok(())
}

pub(in super::super) fn install_mouse_settings(
    state: &mut RuntimeState,
    settings: &MouseSettings,
) -> Result<(), String> {
    for device in state.input_devices.mice.values_mut() {
        configure_mouse_device(device, settings)?;
    }
    Ok(())
}

pub(in super::super) fn install_touchpad_settings(
    state: &mut RuntimeState,
    settings: &TouchpadSettings,
) -> Result<(), String> {
    for device in state.input_devices.touchpads.values_mut() {
        configure_touchpad_device(device, settings)?;
    }
    Ok(())
}

fn process_touchpad_gesture_event(
    state: &mut RuntimeState,
    event: &InputEvent<LibinputInputBackend>,
) -> Option<bool> {
    if state.secure_session_locked() {
        if matches!(
            event,
            InputEvent::GestureSwipeBegin { .. }
                | InputEvent::GestureSwipeUpdate { .. }
                | InputEvent::GestureSwipeEnd { .. }
        ) {
            if state.touchpad_gestures.reset() {
                finish_horizontal_layout_scroll(state, true, None);
            }
            state.native_escape_shortcut.cancel_gestures();
            return Some(false);
        }
        return None;
    }

    let gesture_event = match event {
        InputEvent::GestureSwipeBegin { event } => {
            let device = event.device();
            let horizontal_scroll_directions = swipe_scroll_directions(state, None);
            state.touchpad_gestures.begin_swipe(
                device.sysname(),
                event.fingers(),
                horizontal_scroll_directions,
            );
            None
        }
        InputEvent::GestureSwipeUpdate { event } => {
            let device = event.device();
            state.touchpad_gestures.update_swipe(
                device.sysname(),
                event.delta_x(),
                event.delta_y(),
                event.time().micros(),
            )
        }
        InputEvent::GestureSwipeEnd { event } => {
            let device = event.device();
            state.touchpad_gestures.end_swipe(
                device.sysname(),
                event.cancelled(),
                event.time().micros(),
            )
        }
        _ => return None,
    };

    Some(gesture_event.is_some_and(|event| dispatch_swipe_gesture(state, event, None)))
}

fn swipe_scroll_directions(
    state: &RuntimeState,
    position: Option<Point<f64, Logical>>,
) -> super::super::touchpad_gestures::HorizontalScrollDirections {
    use super::super::touchpad_gestures::HorizontalScrollDirections;
    let scrolling_layout = state
        .wayland
        .as_ref()
        .is_some_and(|frontend| frontend.can_scroll_layout_horizontally_at(position));
    if !scrolling_layout {
        return HorizontalScrollDirections::default();
    }
    HorizontalScrollDirections {
        left: state.native_escape_shortcut.gesture_invokes(
            ShortcutGesture::ThreeFingerSwipeLeft,
            ShortcutAction::WindowSwitcher,
        ),
        right: state.native_escape_shortcut.gesture_invokes(
            ShortcutGesture::ThreeFingerSwipeRight,
            ShortcutAction::WindowSwitcher,
        ),
    }
}

pub(super) fn dispatch_swipe_gesture(
    state: &mut RuntimeState,
    gesture_event: super::super::touchpad_gestures::TouchpadGestureEvent,
    position: Option<Point<f64, Logical>>,
) -> bool {
    use super::super::touchpad_gestures::TouchpadGestureEvent;

    if state.secure_session_locked() {
        if matches!(
            gesture_event,
            TouchpadGestureEvent::HorizontalScrollEnd { .. }
        ) {
            finish_horizontal_layout_scroll(state, true, None);
        }
        state.native_escape_shortcut.cancel_gestures();
        return false;
    }

    match gesture_event {
        TouchpadGestureEvent::HorizontalScrollBegin { delta_x } => {
            let handled = update_horizontal_layout_scroll(state, delta_x);
            if handled {
                info!("began continuous scrolling-layout gesture");
            }
            return handled;
        }
        TouchpadGestureEvent::HorizontalScrollUpdate { delta_x } => {
            return update_horizontal_layout_scroll(state, delta_x);
        }
        TouchpadGestureEvent::HorizontalScrollEnd {
            cancelled,
            projected_delta_x,
        } => {
            return finish_horizontal_layout_scroll(state, cancelled, Some(projected_delta_x));
        }
        TouchpadGestureEvent::Trigger(_)
        | TouchpadGestureEvent::Repeat(_)
        | TouchpadGestureEvent::End(_) => {}
    }

    let (gesture, disposition) = match gesture_event {
        TouchpadGestureEvent::Trigger(gesture) => (
            gesture,
            state.native_escape_shortcut.observe_gesture(gesture),
        ),
        TouchpadGestureEvent::Repeat(gesture) => (
            gesture,
            state.native_escape_shortcut.observe_gesture_repeat(gesture),
        ),
        TouchpadGestureEvent::End(gesture) => {
            (gesture, state.native_escape_shortcut.end_gesture(gesture))
        }
        TouchpadGestureEvent::HorizontalScrollBegin { .. }
        | TouchpadGestureEvent::HorizontalScrollUpdate { .. }
        | TouchpadGestureEvent::HorizontalScrollEnd { .. } => {
            unreachable!("continuous scroll events return before shortcut dispatch")
        }
    };
    let handled = execute_shortcut_disposition_at(state, disposition, position);
    if handled {
        info!(
            ?gesture,
            "recognized configured compositor shortcut gesture"
        );
    }
    handled
}

fn update_horizontal_layout_scroll(state: &mut RuntimeState, delta_x: f64) -> bool {
    let Some(frame) = state
        .wayland
        .as_mut()
        .and_then(|frontend| frontend.scroll_layout_horizontally(delta_x))
    else {
        return false;
    };
    let changed = !frame.placements.is_empty();
    for (window, geometry) in frame.placements {
        super::window_management::queue_transient_window_placement_for_monitor(
            state,
            &window,
            geometry,
            frame.monitor_geometry,
            WindowPlacementPhase::Update,
            WindowPlacementChange::Move,
        );
    }
    if changed {
        state.scene_sync.mark_dirty();
    }
    changed
}

fn update_mouse_wheel_layout_scroll(state: &mut RuntimeState, vertical_delta: f64) -> bool {
    let Some(frame) = state
        .wayland
        .as_mut()
        .and_then(|frontend| frontend.scroll_layout_with_mouse_wheel(vertical_delta))
    else {
        return false;
    };
    let changed = !frame.placements.is_empty();
    for (window, geometry) in frame.placements {
        super::window_management::queue_transient_window_placement_for_monitor(
            state,
            &window,
            geometry,
            frame.monitor_geometry,
            WindowPlacementPhase::Update,
            WindowPlacementChange::Move,
        );
    }
    if changed {
        state.scene_sync.mark_dirty();
    }
    changed
}

/// Scrolls the scrolling layout as the wheel's direction and speed settings
/// say. False where there is nothing to scroll.
fn scroll_layout_by_wheel_steps(state: &mut RuntimeState, up: bool, steps: f64) -> bool {
    let scrolls = state.wayland.as_ref().is_some_and(|frontend| {
        frontend.can_scroll_layout_horizontally()
            && !frontend
                .input_layout
                .as_ref()
                .is_some_and(InputLayoutSnapshot::exclusive_shell)
    });
    if !scrolls {
        return false;
    }
    let delta = steps * WHEEL_ANGLE_PER_STEP;
    update_mouse_wheel_layout_scroll(state, if up { -delta } else { delta });
    finish_horizontal_layout_scroll(state, false, None);
    true
}

fn finish_horizontal_layout_scroll(
    state: &mut RuntimeState,
    cancelled: bool,
    projected_delta_x: Option<f64>,
) -> bool {
    let Some(frame) = state.wayland.as_mut().and_then(|frontend| {
        frontend.finish_layout_horizontal_scroll(cancelled, projected_delta_x)
    }) else {
        return false;
    };
    let selected = frame.selected.clone();
    let changed = !frame.placements.is_empty();
    for (window, geometry) in frame.placements {
        super::window_management::queue_transient_window_placement_for_monitor(
            state,
            &window,
            geometry,
            frame.monitor_geometry,
            WindowPlacementPhase::End,
            WindowPlacementChange::Move,
        );
    }
    if !cancelled && let Some(selected) = selected {
        super::window_management::activate_window(state, &selected, SERIAL_COUNTER.next_serial());
    }
    if changed {
        state.scene_sync.mark_dirty();
    }
    changed
}

fn process_input_event(
    state: &mut RuntimeState,
    mut event: InputEvent<LibinputInputBackend>,
    had_user_activity: &mut bool,
) -> bool {
    let mut tablet_clients_changed = false;
    let pointer_kinds = state.input_devices.pointer_kinds();
    if let InputEvent::DeviceAdded { device } = &mut event {
        info!(device = %device.name(), node = device.sysname(), "input device added");
        tablet_clients_changed = tablet::register_device(state, device);
        if Device::has_capability(device, DeviceCapability::Touch) {
            state
                .input_devices
                .touchscreens
                .insert(device.sysname().to_owned(), device.clone());
        }
        if Device::has_capability(device, DeviceCapability::Keyboard) {
            if let Some(led_state) = state
                .wayland
                .as_ref()
                .and_then(|frontend| frontend.seat.get_keyboard())
                .map(|keyboard| keyboard.led_state())
            {
                device.led_update(led_state.into());
            }
            state
                .input_devices
                .keyboards
                .insert(device.sysname().to_owned(), device.clone());
        }
        let touchpad = is_touchpad_device(device);
        if touchpad {
            let settings = state
                .wayland
                .as_ref()
                .map(|frontend| frontend.settings.touchpad().clone())
                .unwrap_or_default();
            // libinput recognizes taps and emits ordinary BTN_LEFT transitions.
            // Keeping recognition at the device boundary lets synthesized
            // clicks use the same Flutter/Wayland focus and grab path as
            // physical buttons.
            if let Err(error) = configure_touchpad_device(device, &settings) {
                warn!(%error, "could not apply persisted touchpad settings");
            }
            state
                .input_devices
                .touchpads
                .insert(device.sysname().to_owned(), device.clone());
        }
        let mouse = is_mouse_device(device);
        if mouse {
            let settings = state
                .wayland
                .as_ref()
                .map(|frontend| frontend.settings.mouse().clone())
                .unwrap_or_default();
            if let Err(error) = configure_mouse_device(device, &settings) {
                warn!(%error, "could not apply persisted mouse settings");
            }
            state
                .input_devices
                .mice
                .insert(device.sysname().to_owned(), device.clone());
        }
        {
            state.input_device_capabilities_changed |=
                state.input_devices.pointer_kinds() != pointer_kinds;
        }
    }

    if let InputEvent::DeviceRemoved { device } = &event {
        info!(device = %device.name(), node = device.sysname(), "input device removed");
        state.power_button.remove_device(device.sysname());
        tablet_clients_changed = tablet::unregister_device(state, device);
        state.input_devices.remove(device.sysname());
        if let Some(frontend) = state.wayland.as_ref() {
            frontend
                .output_window_membership
                .remove_touch_device(device.sysname());
        }
        {
            state.screen_off_touch.remove_device(device.sysname());
            state.input_device_capabilities_changed |=
                state.input_devices.pointer_kinds() != pointer_kinds;
        }
        let reset = InputDeviceReset {
            keyboard: Device::has_capability(device, DeviceCapability::Keyboard),
            pointer: Device::has_capability(device, DeviceCapability::Pointer),
            touch: Device::has_capability(device, DeviceCapability::Touch),
        };
        if reset.any() {
            reset_input_devices(state, reset);
        }
        return reset.any() || tablet_clients_changed;
    }

    if let InputEvent::Keyboard {
        event: key_event, ..
    } = &event
    {
        // KEY_POWER (116) plus the XKB offset. Handle the entire physical key
        // sequence before note_user_activity: waking first would invert an
        // off-to-on toggle, and routing the release would undo on-to-off.
        // Power plus Volume Down is the mobile shell's screenshot.
        let chords = state
            .wayland
            .as_ref()
            .is_some_and(|frontend| frontend.mobile_shell);
        // KEY_WAKEUP (143) wakes the built-in panel and reaches no client.
        if key_event.key_code().raw() == 143 + 8 {
            state.wake_key_pressed |= key_event.state() == KeyState::Pressed
                && (state
                    .wayland
                    .as_ref()
                    .is_none_or(|frontend| frontend.settings.double_tap_to_wake())
                    || !wake_gestures::is_double_tap(&key_event.device().name()));
            return false;
        }
        // Shoulder triggers become touches and reach no client as keys.
        if let Some(trigger) = trigger_touch::trigger(key_event.key_code().raw()) {
            return trigger_touch::handle(
                state,
                trigger,
                key_event.state() == KeyState::Pressed,
                key_event.time(),
            );
        }
        if key_event.key_code().raw() == 116 + 8 {
            state.power_button.note_key(
                key_event.device().sysname(),
                key_event.state() == KeyState::Pressed,
                chords,
                std::time::Instant::now(),
            );
            return false;
        }
        // KEY_VOLUMEDOWN (114).
        if key_event.key_code().raw() == 114 + 8 {
            use super::super::idle_policy::VolumeDownRoute;
            let keycode = key_event.key_code();
            match state
                .power_button
                .note_volume_down(key_event.state() == KeyState::Pressed, chords)
            {
                VolumeDownRoute::Deliver => {}
                VolumeDownRoute::Take => return false,
                VolumeDownRoute::HoldBack => {
                    hold_back_volume_down(state, keycode);
                    return false;
                }
                VolumeDownRoute::DeliverHeldPress => {
                    let time = key_event.time();
                    let pressed =
                        process_keyboard_transition(state, keycode, KeyState::Pressed, time);
                    return process_keyboard_transition(state, keycode, KeyState::Released, time)
                        || pressed;
                }
            }
        }
        return process_keyboard_transition(
            state,
            key_event.key_code(),
            key_event.state(),
            key_event.time(),
        );
    }

    let mut touch_output_id = None;
    let mut touch_mapping = None;
    {
        use crate::screen_off_touch::Event as TouchPowerEvent;
        let touch = match &event {
            InputEvent::TouchDown { event, .. } => Some((
                event.device(),
                TouchPowerEvent::Down(i32::from(event.slot())),
            )),
            InputEvent::TouchMotion { event, .. } => Some((
                event.device(),
                TouchPowerEvent::Motion(i32::from(event.slot())),
            )),
            InputEvent::TouchUp { event, .. } => {
                Some((event.device(), TouchPowerEvent::Up(i32::from(event.slot()))))
            }
            InputEvent::TouchCancel { event, .. } => {
                Some((event.device(), TouchPowerEvent::Cancel))
            }
            InputEvent::TouchFrame { event, .. } => Some((event.device(), TouchPowerEvent::Frame)),
            _ => None,
        };
        if let Some((device, touch)) = touch {
            let (output_id, mapping, powered) = state
                .wayland
                .as_ref()
                .map(|frontend| {
                    let output = touch_output_for_device(frontend, &device);
                    // A dark panel's touchscreen is off with it, as a sleeping
                    // panel's is, while another output stays lit.
                    let powered = !touchscreen_on_dark_panel(frontend, &device)
                        && output.is_none_or(|output| state.output_lit(output.id, output.powered));
                    let mapping = output
                        .map(|output| (output.logical_geometry, output.transform))
                        .unwrap_or((frontend.touch_bounds, frontend.touch_transform));
                    (output.map(|output| output.id), Some(mapping), powered)
                })
                .unwrap_or((None, None, true));
            touch_output_id = output_id;
            touch_mapping = mapping;
            // The root fingerprint listener has its own read-only evdev stream.
            // Only its bounded presentation or an explicit wake gesture/button
            // may wake this panel; raw DOWN/MOTION must not expose the lock UI.
            if state
                .screen_off_touch
                .suppress(device.sysname(), output_id, touch, powered)
            {
                return false;
            }
        }
    }

    if state.fingerprint.active()
        && matches!(
            &event,
            InputEvent::TouchDown { .. }
                | InputEvent::TouchMotion { .. }
                | InputEvent::TouchUp { .. }
                | InputEvent::TouchCancel { .. }
                | InputEvent::TouchFrame { .. }
        )
    {
        return false;
    }

    // libinput's own event type has an inherent `switch()`; ask Smithay's.
    if let InputEvent::SwitchToggle { event } = &event
        && SwitchToggleEvent::switch(event) == Some(Switch::Lid)
    {
        let closed = SwitchToggleEvent::state(event) == SwitchState::On;
        state.lid.note_toggle(closed);
        if !closed {
            // Opening the lid asks to see the panel, as a key press would.
            state.note_user_activity();
        }
        return false;
    }

    if !matches!(&event, InputEvent::DeviceAdded { .. }) {
        *had_user_activity = true;
    }

    // New windows open where the user last pressed: the phone or a desk.
    if let Some(frontend) = state.wayland.as_mut() {
        let output = match &event {
            InputEvent::TouchDown { .. } => touch_output_id,
            InputEvent::PointerButton { event, .. }
                if event.state() == smithay::backend::input::ButtonState::Pressed =>
            {
                frontend.output_id_at(frontend.pointer_location)
            }
            _ => None,
        };
        frontend.note_press_output(output);
        match &event {
            InputEvent::TouchDown { .. } | InputEvent::TouchUp { .. } => {
                frontend.note_phone_interaction(touch_output_id);
            }
            InputEvent::Keyboard { event, .. }
                if event.state() == smithay::backend::input::KeyState::Pressed =>
            {
                let press_output = frontend.last_press_output;
                frontend.note_phone_interaction(press_output);
            }
            _ => {}
        }
        if matches!(&event, InputEvent::TouchDown { .. })
            && output.is_some_and(|output| state.idle_policy.phone_output() == Some(output))
        {
            state
                .idle_policy
                .note_phone_touch(std::time::Instant::now());
        }
    }

    if let Some(flush_clients) = process_touchpad_gesture_event(state, &event) {
        return flush_clients;
    }

    if tablet::process_event(state, &event) {
        return true;
    }

    if tablet_clients_changed {
        return true;
    }

    process_flutter_input_event(state, event, touch_mapping)
}

/// Ends the touches of a display that went dark: the filter keeps their
/// releases, so the shell and the clients would hold them down for good.
pub(in super::super) fn cancel_darkened_touches(state: &mut RuntimeState) {
    if !state.screen_off_touch.has_contacts() {
        return;
    }
    let mut filter = std::mem::take(&mut state.screen_off_touch);
    let darkened = filter.take_darkened(|id| {
        state
            .wayland
            .as_ref()
            .and_then(|frontend| frontend.outputs.iter().find(|output| output.id == id))
            .is_some_and(|output| state.output_lit(output.id, output.powered))
    });
    state.screen_off_touch = filter;
    if darkened.is_empty() {
        return;
    }
    reset_input_devices(
        state,
        InputDeviceReset {
            keyboard: false,
            pointer: false,
            touch: true,
        },
    );
    info!(
        contacts = darkened.len(),
        "ended the touches of a dark screen"
    );
}

pub(in super::super) fn reset_all_input_devices(state: &mut RuntimeState) {
    {
        state.power_button = Default::default();
    }
    reset_input_devices(state, InputDeviceReset::ALL);
}

pub(in super::super) fn install_keyboard_settings(
    state: &mut RuntimeState,
    settings: &KeyboardSettings,
) -> Result<Vec<String>, Box<dyn Error>> {
    let layout_names = settings.compiled_layout_names()?;
    let names = settings.xkb_names();
    // Retire every key against the old map before replacing it. A later
    // physical release is consumed, so neither Flutter nor a client can keep
    // a modifier logically held across the keymap boundary.
    reset_input_devices(
        state,
        InputDeviceReset {
            keyboard: true,
            pointer: false,
            touch: false,
        },
    );
    let keyboard = state
        .wayland
        .as_ref()
        .and_then(|frontend| frontend.seat.get_keyboard())
        .ok_or("seat has no keyboard")?;
    keyboard.set_xkb_config(
        state,
        XkbConfig {
            rules: "evdev",
            model: "pc105",
            layout: &names.layout,
            variant: &names.variant,
            options: Some(names.options),
        },
    )?;
    SHELL_KEYMAP_REVISION.fetch_add(1, Ordering::Release);
    keyboard.change_repeat_info(
        i32::try_from(settings.repeat_rate_hz)?,
        i32::try_from(settings.repeat_delay_ms)?,
    );
    {
        let frontend = state.frontend_mut();
        if let Some(compose) = frontend.flutter_compose.as_mut() {
            compose.reset();
        }
        frontend.keyboard_layout_names = layout_names.clone();
        frontend.active_keyboard_layout = 0;
        frontend.keyboard_configuration_changed = true;
    }
    super::input_method::refresh_keyboard_grab(
        state,
        i32::try_from(settings.repeat_rate_hz)?,
        i32::try_from(settings.repeat_delay_ms)?,
    );
    state.frontend().refresh_eis_keymaps();
    Ok(layout_names)
}

fn reset_input_devices(state: &mut RuntimeState, reset: InputDeviceReset) {
    // End direct-touch shortcut lifecycles before a seat-wide reset clears
    // their shortcut owner; otherwise the window switcher cannot finish.
    if reset.touch {
        super::input_deck::cancel_screen_gestures(state);
        let actions = state
            .wayland
            .as_mut()
            .map(|frontend| frontend.touch_gestures.cancel_all())
            .unwrap_or_default();
        touch_gestures::apply_actions(state, actions);
        flutter_route::end_shell_touch_grab(state, InputTime::now());
    }
    if reset.keyboard {
        state.native_escape_shortcut.reset();
        cancel_flutter_repeat(state);
    }
    if reset.pointer {
        if state.touchpad_gestures.reset() {
            finish_horizontal_layout_scroll(state, true, None);
        }
        state.native_escape_shortcut.cancel_gestures();
    }
    state
        .flutter_input
        .cancel_device_lifecycles(reset.pointer, reset.touch);
    let Some(frontend) = state.wayland.as_mut() else {
        return;
    };
    let time = InputTime::now();
    let pointer = reset
        .pointer
        .then(|| frontend.seat.get_pointer().expect("seat has no pointer"));
    let touch = reset
        .touch
        .then(|| frontend.seat.get_touch().expect("seat has no touch"));
    let keyboard = reset
        .keyboard
        .then(|| frontend.seat.get_keyboard().expect("seat has no keyboard"));
    let mut pointer_buttons = if reset.pointer {
        let mut buttons = std::mem::take(&mut frontend.wayland_pointer_buttons)
            .into_iter()
            .collect::<Vec<_>>();
        buttons.sort_unstable();
        {
            frontend.client_pointer_capture = None;
            frontend.pointer_constraint_escape.reset();
            frontend.client_pointer_buttons.clear();
            frontend.client_pointer_presses.clear();
            frontend.flutter_pointer_press = None;
            frontend.shell_window_grab_active = false;
            frontend.set_clipboard_drag_active(false);
            frontend.retired_pointer_buttons.clear();
            frontend.set_routed_pointer_target(RoutedPointerTarget::Flutter);
        }
        buttons
    } else {
        Vec::new()
    };
    let cancel_client_touch = reset.touch
        && (!frontend.client_touch_routes.is_empty()
            || touch.as_ref().is_some_and(|touch| touch.is_grabbed()));
    if reset.touch {
        {
            frontend.flutter_touch_slots.clear();
            frontend.flutter_observed_touch_slots.clear();
            frontend.client_touch_routes.clear();
            frontend.edge_swipe_candidates.clear();
            frontend.client_touch_frame_pending = false;
        }
    }

    // Once this list is empty the shell keyboard's late releases go nowhere.
    // Retiring its keys as well would swallow their next press.
    let shell_keys = if reset.keyboard {
        std::mem::take(&mut frontend.shell_keyboard_keys)
    } else {
        HashSet::new()
    };
    let previously_retired_keys = if reset.keyboard {
        frontend.retired_keyboard_keys.clone()
    } else {
        HashSet::new()
    };
    if let Some(keyboard) = keyboard.as_ref() {
        for keycode in keyboard.pressed_keys() {
            if !shell_keys.contains(&keycode.raw()) {
                frontend.retired_keyboard_keys.insert(keycode.raw());
            }
        }
    }
    if let Some(pointer) = pointer {
        let had_buttons = !pointer_buttons.is_empty();
        let had_grab = pointer.is_grabbed();
        for button in pointer_buttons.drain(..) {
            pointer.button(
                state,
                &ButtonEvent {
                    button,
                    state: ButtonState::Released,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
        }
        if pointer.is_grabbed() {
            pointer.unset_grab(state, SERIAL_COUNTER.next_serial(), time);
        }
        if had_buttons || had_grab {
            pointer.frame(state);
        }
    }

    if cancel_client_touch && let Some(touch) = touch {
        touch.cancel(state);
        if touch.is_grabbed() {
            touch.unset_grab(state);
        }
    }

    if let Some(keyboard) = keyboard {
        let mut pressed_keys = keyboard.pressed_keys().into_iter().collect::<Vec<_>>();
        pressed_keys.sort_unstable_by_key(|keycode| keycode.raw());
        for keycode in pressed_keys {
            let raw_keycode = keycode.raw();
            let was_retired = previously_retired_keys.contains(&raw_keycode);
            super::input_method::input_key(
                state,
                &keyboard,
                keycode,
                KeyState::Released,
                SERIAL_COUNTER.next_serial(),
                time,
                move |_, _, _| {
                    if was_retired {
                        FilterResult::Intercept(())
                    } else {
                        FilterResult::Forward
                    }
                },
            );
        }
        if keyboard.is_grabbed() {
            keyboard.unset_grab(state);
        }
    }
    state.scene_sync.mark_dirty();
}

fn flutter_unicode_for_keysym(
    compose: Option<&mut xkb::compose::State>,
    keysym: xkb::Keysym,
) -> u32 {
    let direct = || keysym.key_char().map(u32::from).unwrap_or(0);
    let Some(compose) = compose else {
        return direct();
    };
    match compose.feed(keysym) {
        xkb::compose::FeedResult::Ignored => direct(),
        xkb::compose::FeedResult::Accepted => match compose.status() {
            xkb::compose::Status::Nothing => direct(),
            xkb::compose::Status::Composing | xkb::compose::Status::Cancelled => 0,
            xkb::compose::Status::Composed => compose
                .utf8()
                .as_deref()
                .and_then(single_unicode_scalar)
                .or_else(|| {
                    compose
                        .keysym()
                        .and_then(|symbol| symbol.key_char().map(u32::from))
                })
                .unwrap_or(0),
        },
    }
}

fn single_unicode_scalar(value: &str) -> Option<u32> {
    let mut characters = value.chars();
    let character = characters.next()?;
    characters.next().is_none().then(|| u32::from(character))
}

fn flutter_key_repeats(key: &smithay::input::keyboard::KeysymHandle<'_>) -> bool {
    let xkb = key
        .xkb()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // SAFETY: the keymap reference is used only while the owning XKB mutex is
    // held and is not retained beyond this call.
    unsafe { xkb.keymap() }.key_repeats(key.raw_code())
}

fn flutter_modifiers_for_key(
    key: &smithay::input::keyboard::KeysymHandle<'_>,
) -> smithay::input::keyboard::ModifiersState {
    let xkb = key
        .xkb()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut modifiers = smithay::input::keyboard::ModifiersState::default();
    // SAFETY: the state reference remains inside the XKB mutex guard.
    modifiers.update_with(unsafe { xkb.state() });
    modifiers
}

/// Deliver a seat keyboard event whose real focus target is the compositor's
/// Flutter shell.
///
/// This is the sole Flutter hardware-key delivery point. Physical keys and
/// keys returned by an input method both arrive here through Smithay's seat.
pub(super) fn dispatch_focused_flutter_key(
    state: &mut RuntimeState,
    key: smithay::input::keyboard::KeysymHandle<'_>,
    key_state: KeyState,
) {
    let raw_keycode = key.raw_code().raw();
    let (dispatch, input_method_owns_repeat) = {
        let frontend = state.frontend_mut();
        let dispatch = match key_state {
            KeyState::Pressed => {
                frontend.flutter_keyboard_keys.insert(raw_keycode);
                true
            }
            KeyState::Released => frontend.flutter_keyboard_keys.remove(&raw_keycode),
        };
        (dispatch, frontend.input_method.flutter_editor_active())
    };
    if !dispatch {
        return;
    }

    let repeatable = matches!(key_state, KeyState::Pressed) && flutter_key_repeats(&key);
    let unicode = if matches!(key_state, KeyState::Pressed) {
        let frontend = state.frontend_mut();
        flutter_unicode_for_keysym(frontend.flutter_compose.as_mut(), key.modified_sym())
    } else {
        key.modified_sym().key_char().map(u32::from).unwrap_or(0)
    };
    let modifiers = flutter_modifiers_for_key(&key);
    state
        .flutter_input
        .handle_keyboard_with_unicode(raw_keycode, key_state, &modifiers, unicode);
    // A repeat comes back through here as a press of the same key: starting
    // the timer again would wait the whole delay before every repeat.
    let already_repeating = state
        .wayland
        .as_ref()
        .is_some_and(|frontend| frontend.flutter_repeat_key == Some(raw_keycode));
    if repeatable && !input_method_owns_repeat && !already_repeating {
        start_flutter_repeat(state, raw_keycode);
    } else if matches!(key_state, KeyState::Released)
        && state
            .wayland
            .as_ref()
            .is_some_and(|frontend| frontend.flutter_repeat_key == Some(raw_keycode))
    {
        cancel_flutter_repeat(state);
    }
}

pub(super) fn leave_focused_flutter_keyboard(state: &mut RuntimeState) {
    cancel_flutter_repeat(state);
    let mut keys = {
        let frontend = state.frontend_mut();
        std::mem::take(&mut frontend.flutter_keyboard_keys)
            .into_iter()
            .collect::<Vec<_>>()
    };
    keys.sort_unstable();
    let modifiers = smithay::input::keyboard::ModifiersState::default();
    for keycode in keys {
        state.flutter_input.handle_keyboard_with_unicode(
            keycode,
            KeyState::Released,
            &modifiers,
            0,
        );
    }
}

/// How long a Volume Down press waits for Power to join it as a
/// screenshot before it changes the volume.
const SCREENSHOT_CHORD_WINDOW: std::time::Duration = std::time::Duration::from_millis(150);

fn hold_back_volume_down(state: &mut RuntimeState, keycode: Keycode) {
    let Some(frontend) = state.wayland.as_ref() else {
        return;
    };
    let loop_handle = frontend.loop_handle.clone();
    let scheduled = loop_handle.insert_source(
        Timer::from_duration(SCREENSHOT_CHORD_WINDOW),
        move |_, _, state| {
            if state.power_button.take_held_volume_down()
                && process_keyboard_transition(state, keycode, KeyState::Pressed, InputTime::now())
                && let Some(frontend) = state.wayland.as_mut()
                && let Err(error) = frontend.display_handle.flush_clients()
            {
                warn!(%error, "could not flush Wayland clients after Volume Down");
            }
            TimeoutAction::Drop
        },
    );
    if let Err(error) = scheduled {
        warn!(%error, "could not hold Volume Down back for the screenshot chord");
        if state.power_button.take_held_volume_down() {
            process_keyboard_transition(state, keycode, KeyState::Pressed, InputTime::now());
        }
    }
}

fn cancel_flutter_repeat(state: &mut RuntimeState) {
    let Some(frontend) = state.wayland.as_mut() else {
        return;
    };
    frontend.flutter_repeat_generation = frontend.flutter_repeat_generation.wrapping_add(1);
    frontend.flutter_repeat_key = None;
    if let Some(token) = frontend.flutter_repeat_token.take() {
        frontend.loop_handle.remove(token);
    }
}

fn start_flutter_repeat(state: &mut RuntimeState, keycode: u32) {
    cancel_flutter_repeat(state);
    let Some(frontend) = state.wayland.as_mut() else {
        return;
    };
    let rate = frontend.settings.keyboard().repeat_rate_hz;
    if rate == 0 {
        return;
    }
    let delay =
        std::time::Duration::from_millis(u64::from(frontend.settings.keyboard().repeat_delay_ms));
    let interval = std::time::Duration::from_secs_f64(1.0 / f64::from(rate));
    frontend.flutter_repeat_generation = frontend.flutter_repeat_generation.wrapping_add(1);
    let generation = frontend.flutter_repeat_generation;
    frontend.flutter_repeat_key = Some(keycode);
    let loop_handle = frontend.loop_handle.clone();
    match loop_handle.insert_source(Timer::from_duration(delay), move |_, _, state| {
        let current = state.wayland.as_ref().is_some_and(|frontend| {
            frontend.flutter_repeat_generation == generation
                && frontend.flutter_repeat_key == Some(keycode)
        });
        if !current || !dispatch_flutter_repeat(state, keycode) {
            return TimeoutAction::Drop;
        }
        TimeoutAction::ToDuration(interval)
    }) {
        Ok(token) => {
            state.frontend_mut().flutter_repeat_token = Some(token);
        }
        Err(error) => {
            warn!(%error, "could not schedule Flutter keyboard repeat");
            cancel_flutter_repeat(state);
        }
    }
}

fn dispatch_flutter_repeat(state: &mut RuntimeState, keycode: u32) -> bool {
    let Some(keyboard) = state
        .wayland
        .as_ref()
        .and_then(|frontend| frontend.seat.get_keyboard())
    else {
        return false;
    };
    let owned = state
        .wayland
        .as_ref()
        .is_some_and(|frontend| frontend.flutter_keyboard_keys.contains(&keycode));
    if !owned {
        return false;
    }
    let time = InputTime::now();
    super::input_method::forward_key(
        state,
        &keyboard,
        Keycode::new(keycode),
        KeyState::Pressed,
        SERIAL_COUNTER.next_serial(),
        time,
        false,
    );
    true
}

/// How long a volume or brightness key is held before it repeats, and how
/// often it then does.
const LEVEL_KEY_REPEAT_DELAY: std::time::Duration = std::time::Duration::from_millis(600);
const LEVEL_KEY_REPEAT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(40);

/// The delay and interval a held shortcut repeats at, `None` when it does
/// not. The keyboard's repeat settings are for typing: a long delay, or no
/// repeat at all, must not hold up a phone's volume buttons.
fn shortcut_repeat_timing(
    disposition: &ShortcutDisposition,
    keyboard: &KeyboardSettings,
) -> Option<(std::time::Duration, std::time::Duration)> {
    if disposition.repeats_system_control() {
        return Some((LEVEL_KEY_REPEAT_DELAY, LEVEL_KEY_REPEAT_INTERVAL));
    }
    (disposition.repeats_with_timer() && keyboard.repeat_rate_hz != 0).then(|| {
        (
            std::time::Duration::from_millis(u64::from(keyboard.repeat_delay_ms)),
            std::time::Duration::from_secs_f64(1.0 / f64::from(keyboard.repeat_rate_hz)),
        )
    })
}

#[cfg(test)]
mod shortcut_repeat_timing_tests {
    use std::time::Duration;

    use super::super::super::keyboard_resize::KeyboardResize;
    use super::*;

    #[test]
    fn volume_and_brightness_keys_ignore_the_typing_repeat() {
        let mut keyboard = KeyboardSettings::default();
        for (delay, rate) in [(4_650, 81), (600, 0)] {
            keyboard.repeat_delay_ms = delay;
            keyboard.repeat_rate_hz = rate;
            for key in [
                ShortcutDisposition::RequestVolumeUp,
                ShortcutDisposition::RequestVolumeDown,
                ShortcutDisposition::RequestBrightnessUp,
                ShortcutDisposition::RequestBrightnessDown,
            ] {
                assert_eq!(
                    shortcut_repeat_timing(&key, &keyboard),
                    Some((Duration::from_millis(600), Duration::from_millis(40)))
                );
            }
        }
    }

    #[test]
    fn other_shortcuts_repeat_as_typing_does() {
        let resize = ShortcutDisposition::RequestResize(KeyboardResize::GrowWidth);
        let mut keyboard = KeyboardSettings::default();
        keyboard.repeat_delay_ms = 300;
        keyboard.repeat_rate_hz = 50;
        assert_eq!(
            shortcut_repeat_timing(&resize, &keyboard),
            Some((Duration::from_millis(300), Duration::from_millis(20)))
        );
        keyboard.repeat_rate_hz = 0;
        assert_eq!(shortcut_repeat_timing(&resize, &keyboard), None);
        keyboard.repeat_rate_hz = 50;
        assert_eq!(
            shortcut_repeat_timing(&ShortcutDisposition::RequestMute, &keyboard),
            None
        );
    }
}

fn start_shortcut_repeat(
    state: &mut RuntimeState,
    keycode: u32,
    disposition: &ShortcutDisposition,
) {
    cancel_flutter_repeat(state);
    let Some(frontend) = state.wayland.as_mut() else {
        return;
    };
    let Some((delay, interval)) = shortcut_repeat_timing(disposition, frontend.settings.keyboard())
    else {
        return;
    };
    frontend.flutter_repeat_generation = frontend.flutter_repeat_generation.wrapping_add(1);
    let generation = frontend.flutter_repeat_generation;
    frontend.flutter_repeat_key = Some(keycode);
    let loop_handle = frontend.loop_handle.clone();
    match loop_handle.insert_source(Timer::from_duration(delay), move |_, _, state| {
        let current = state.wayland.as_ref().is_some_and(|frontend| {
            frontend.flutter_repeat_generation == generation
                && frontend.flutter_repeat_key == Some(keycode)
        });
        if !current || !dispatch_shortcut_repeat(state, keycode) {
            return TimeoutAction::Drop;
        }
        TimeoutAction::ToDuration(interval)
    }) {
        Ok(token) => {
            state.frontend_mut().flutter_repeat_token = Some(token);
        }
        Err(error) => {
            warn!(%error, "could not schedule shortcut repeat");
            cancel_flutter_repeat(state);
        }
    }
}

fn dispatch_shortcut_repeat(state: &mut RuntimeState, xkb_keycode: u32) -> bool {
    let Some(evdev_keycode) = xkb_keycode.checked_sub(8) else {
        return false;
    };
    let disposition = state.native_escape_shortcut.observe(evdev_keycode, true);
    if state.secure_session_locked() {
        return adjust_locked_call(state, &disposition);
    }
    if !disposition.repeats_with_timer() {
        return false;
    }
    execute_shortcut_disposition(state, disposition)
}

/// Changes the volume of the call or the alarm that rings. False when nothing
/// rings.
fn adjust_ringing_volume(state: &mut RuntimeState, up: bool) -> bool {
    let Some(ringing) = state.ringing() else {
        return false;
    };
    let Some(frontend) = state.wayland.as_mut() else {
        return false;
    };
    const STEP: f64 = 0.05;
    let delta = if up { STEP } else { -STEP };
    let current = frontend.settings.ringing_volume(ringing);
    match frontend
        .settings
        .set_ringing_volume(ringing, current + delta)
    {
        Ok((previous, applied)) => {
            let previous_percent = (previous * 100.0).round().clamp(0.0, 100.0) as u8;
            let applied_percent = (applied * 100.0).round().clamp(0.0, 100.0) as u8;
            state.pending_ring_volume_events.push_back((
                ringing,
                previous_percent,
                applied_percent,
            ));
            state.ring_settings_sync_pending = true;
            denial_platform::loop_wake::wake();
        }
        Err(error) => {
            warn!(%error, "could not adjust the volume of what rings");
        }
    }
    true
}

fn adjust_locked_call(state: &mut RuntimeState, disposition: &ShortcutDisposition) -> bool {
    let up = match disposition {
        ShortcutDisposition::RequestVolumeUp => true,
        ShortcutDisposition::RequestVolumeDown => false,
        _ => return false,
    };
    if adjust_ringing_volume(state, up) {
        return true;
    }
    if let Some(controls) = &state.system_controls {
        controls.adjust_locked_call(up);
    }
    true
}

fn intercept_native_escape(
    state: &mut RuntimeState,
    xkb_keycode: u32,
    key_state: KeyState,
) -> bool {
    // Smithay/XKB keycodes carry the conventional eight-code offset over the
    // Linux evdev values emitted by libinput.
    let Some(evdev_keycode) = xkb_keycode.checked_sub(8) else {
        return false;
    };
    if key_state == KeyState::Released
        && state
            .wayland
            .as_ref()
            .is_some_and(|frontend| frontend.flutter_repeat_key == Some(xkb_keycode))
    {
        cancel_flutter_repeat(state);
    }
    let disposition = state
        .native_escape_shortcut
        .observe(evdev_keycode, key_state == KeyState::Pressed);
    // VT switching is a seat-level escape, not a client, window, or shell
    // action. Keep it available while the native lock screen owns input.
    if let ShortcutDisposition::RequestVtSwitch(vt) = &disposition {
        return execute_shortcut_disposition(state, ShortcutDisposition::RequestVtSwitch(*vt));
    }
    // A shortcut recording takes every other key but the emergency exit,
    // and the releases of the keys it took. Locking cancels it.
    let locked = state.secure_session_locked();
    if disposition != ShortcutDisposition::RequestShutdown
        && let Some(frontend) = state.wayland.as_mut()
        && frontend.shortcut_recording.take_key(
            &state.native_escape_shortcut,
            evdev_keycode,
            key_state == KeyState::Pressed,
            locked,
        )
    {
        return true;
    }
    if locked {
        if adjust_locked_call(state, &disposition) {
            if key_state == KeyState::Pressed {
                start_shortcut_repeat(state, xkb_keycode, &disposition);
            }
            return true;
        }
        return match disposition {
            ShortcutDisposition::Forward => false,
            ShortcutDisposition::RequestLock => {
                if let Some(authentication) = state.authentication.as_ref() {
                    authentication.lock();
                }
                true
            }
            ShortcutDisposition::RequestShutdown => {
                state
                    .lifecycle
                    .request_shutdown(ShutdownReason::NativeEscapeShortcut);
                true
            }
            // Shortcut state still observes every transition so releases stay
            // balanced, but locked sessions cannot trigger client/window or
            // system-control actions.
            _ => true,
        };
    }
    // The shortcut engine has observed the key either way, so its modifier
    // and chord state stays balanced while an app holds the shortcuts.
    if let Some(frontend) = state.wayland.as_mut() {
        let inhibit = &mut frontend.shortcuts_inhibit;
        if key_state == KeyState::Released {
            if inhibit.take_forwarded_release(xkb_keycode) {
                return false;
            }
        } else {
            let forwarded = inhibit.active() && !disposition.survives_shortcuts_inhibit();
            inhibit.note_press(xkb_keycode, forwarded);
            if forwarded {
                state.native_escape_shortcut.pass_through_key(evdev_keycode);
                return false;
            }
        }
    }
    let repeats = (key_state == KeyState::Pressed && disposition.repeats_with_timer())
        .then(|| disposition.clone());
    let handled = execute_shortcut_disposition(state, disposition);
    if !handled && key_state == KeyState::Pressed {
        state.native_escape_shortcut.pass_through_key(evdev_keycode);
    }
    if handled && let Some(disposition) = repeats {
        start_shortcut_repeat(state, xkb_keycode, &disposition);
    }
    handled
}

/// A mouse button, or a step of the wheel, that a shortcut may name. True
/// when it goes nowhere else. Unlike a key, it does nothing in a locked
/// session.
fn intercept_pointer_shortcut(state: &mut RuntimeState, code: u32, pressed: bool) -> bool {
    let locked = state.secure_session_locked();
    if locked && pressed {
        return false;
    }
    let disposition = state.native_escape_shortcut.observe(code, pressed);
    if disposition != ShortcutDisposition::RequestShutdown
        && let Some(frontend) = state.wayland.as_mut()
        && frontend.shortcut_recording.take_key(
            &state.native_escape_shortcut,
            code,
            pressed,
            locked,
        )
    {
        return true;
    }
    if locked {
        return disposition != ShortcutDisposition::Forward;
    }
    let inhibited = pressed
        && !disposition.survives_shortcuts_inhibit()
        && state
            .wayland
            .as_ref()
            .is_some_and(|frontend| frontend.shortcuts_inhibit.active());
    let handled = !inhibited && execute_shortcut_disposition(state, disposition);
    if pressed && !handled {
        state.native_escape_shortcut.pass_through_key(code);
    }
    handled
}

pub(super) fn execute_shortcut_disposition(
    state: &mut RuntimeState,
    disposition: ShortcutDisposition,
) -> bool {
    execute_shortcut_disposition_at(state, disposition, None)
}

fn execute_shortcut_disposition_at(
    state: &mut RuntimeState,
    disposition: ShortcutDisposition,
    _position: Option<Point<f64, Logical>>,
) -> bool {
    match disposition {
        ShortcutDisposition::Forward => false,
        ShortcutDisposition::Consume => true,
        ShortcutDisposition::RequestScrollLayout { up } => {
            scroll_layout_by_wheel_steps(state, up, 1.0)
        }
        ShortcutDisposition::RequestVtSwitch(vt) => {
            let result = if let Some(frontend) = state.wayland.as_mut() {
                frontend
                    .session
                    .change_vt(vt)
                    .map_err(|error| error.to_string())
            } else {
                Err("Wayland frontend is unavailable".to_owned())
            };
            match result {
                Ok(()) => info!(vt, "requested virtual terminal switch"),
                Err(error) => warn!(%error, vt, "could not switch virtual terminal"),
            }
            true
        }
        ShortcutDisposition::RequestShutdown => {
            state
                .lifecycle
                .request_shutdown(ShutdownReason::NativeEscapeShortcut);
            true
        }
        ShortcutDisposition::PluginAction(id) => {
            if state.secure_session_locked() {
                return false;
            }
            state.plugin_actions.queue(id, None)
        }
        ShortcutDisposition::RequestApplications => {
            if state.secure_session_locked() {
                return false;
            }
            state
                .plugin_actions
                .queue(crate::plugin_actions::LEGACY_LAUNCHER_ACTION.into(), None)
        }
        ShortcutDisposition::RequestDashboard => {
            state.queue_shell_action(super::super::wire::ShellAction::Dashboard, None);
            true
        }
        ShortcutDisposition::RequestOverview => {
            {
                let monitor_id = prepare_shell_overlay_action(state, _position);
                state.queue_shell_action(super::super::wire::ShellAction::Overview, monitor_id);
            }
            true
        }
        ShortcutDisposition::RequestOpenOverview => {
            let monitor_id = prepare_shell_overlay_action(state, _position);
            state.queue_shell_action(super::super::wire::ShellAction::OpenOverview, monitor_id);
            true
        }
        // The shell knows whether one is open. Without one, an app holding
        // the pointer keeps it.
        ShortcutDisposition::RequestCloseOverview => {
            state.queue_shell_action(super::super::wire::ShellAction::CloseOverview, None);
            true
        }
        direction @ (ShortcutDisposition::RequestPreviousWorkspace
        | ShortcutDisposition::RequestNextWorkspace) => {
            {
                let delta = if matches!(direction, ShortcutDisposition::RequestPreviousWorkspace) {
                    -1
                } else {
                    1
                };
                let Some(monitor_id) = prepare_shell_overlay_action(state, _position) else {
                    return false;
                };
                let target = state
                    .wayland
                    .as_ref()
                    .and_then(|frontend| frontend.adjacent_workspace(monitor_id, delta));
                let Some(target) = target else {
                    return false;
                };
                return super::window_management::switch_monitor_workspace(
                    state, monitor_id, target,
                );
            }
        }
        ShortcutDisposition::RequestSwitchWorkspace(workspace_id) => {
            {
                let Some(monitor_id) = prepare_shell_overlay_action(state, _position) else {
                    return false;
                };
                return super::window_management::switch_monitor_workspace(
                    state,
                    monitor_id,
                    workspace_id,
                );
            }
        }
        direction @ (ShortcutDisposition::RequestMoveToPreviousWorkspace
        | ShortcutDisposition::RequestMoveToNextWorkspace) => {
            {
                let delta = if matches!(
                    direction,
                    ShortcutDisposition::RequestMoveToPreviousWorkspace
                ) {
                    -1
                } else {
                    1
                };
                let Some((window_id, monitor_id)) =
                    super::window_management::focused_workspace_window(state)
                else {
                    return false;
                };
                let target = state
                    .wayland
                    .as_ref()
                    .and_then(|frontend| frontend.adjacent_workspace(monitor_id, delta));
                let Some(target) = target else {
                    return false;
                };
                return super::window_management::move_window_to_workspace(
                    state, window_id, None, target, true,
                );
            }
        }
        ShortcutDisposition::RequestMoveToWorkspace(workspace_id) => {
            {
                let Some((window_id, _)) =
                    super::window_management::focused_workspace_window(state)
                else {
                    return false;
                };
                return super::window_management::move_window_to_workspace(
                    state,
                    window_id,
                    None,
                    workspace_id,
                    true,
                );
            }
        }
        ShortcutDisposition::RequestResize(action) => {
            super::window_management::resize_focused_toplevel(state, action);
            true
        }
        ShortcutDisposition::RequestToggleVerticalMaximize => {
            super::window_management::toggle_shell_vertical_maximize_focused_toplevel(state);
            true
        }
        ShortcutDisposition::RequestFocus(direction) => {
            {
                let shell_owns_scene = state
                    .wayland
                    .as_ref()
                    .and_then(|frontend| frontend.input_layout.as_ref())
                    .is_some_and(InputLayoutSnapshot::exclusive_shell);
                if shell_owns_scene {
                    let action = match direction {
                        LayoutDirection::Left => super::super::wire::ShellAction::FocusLeft,
                        LayoutDirection::Right => super::super::wire::ShellAction::FocusRight,
                        LayoutDirection::Up => super::super::wire::ShellAction::FocusUp,
                        LayoutDirection::Down => super::super::wire::ShellAction::FocusDown,
                    };
                    state.queue_shell_action(action, None);
                    true
                } else {
                    super::window_management::focus_toplevel_in_direction(state, direction);
                    true
                }
            }
        }
        ShortcutDisposition::RequestFocusMonitor { forward } => {
            focus_adjacent_monitor(state, forward)
        }
        ShortcutDisposition::RequestSwap(direction) => {
            super::window_management::swap_toplevel_in_direction(state, direction);
            true
        }
        ShortcutDisposition::RequestWindowSwitcherNext => {
            {
                let monitor_id = prepare_shell_overlay_action(state, _position);
                state.queue_shell_action(
                    super::super::wire::ShellAction::WindowSwitcherNext,
                    monitor_id,
                );
            }
            true
        }
        ShortcutDisposition::RequestWindowSwitcherPrevious => {
            {
                let monitor_id = prepare_shell_overlay_action(state, _position);
                state.queue_shell_action(
                    super::super::wire::ShellAction::WindowSwitcherPrevious,
                    monitor_id,
                );
            }
            true
        }
        ShortcutDisposition::RequestWindowSwitcherEnd { forward } => {
            state.queue_shell_action(super::super::wire::ShellAction::WindowSwitcherEnd, None);
            !forward
        }
        ShortcutDisposition::RequestClipboard => {
            {
                let monitor_id = prepare_shell_overlay_action(state, _position);
                state.queue_shell_action(super::super::wire::ShellAction::Clipboard, monitor_id);
            }
            true
        }
        ShortcutDisposition::RequestScreenshotRegion => {
            {
                let monitor_id = prepare_shell_overlay_action(state, _position);
                state.request_screenshot_selection(monitor_id);
            }
            true
        }
        ShortcutDisposition::RequestMinimize => {
            super::window_management::minimize_focused_toplevel(state);
            true
        }
        ShortcutDisposition::RequestMinimizeAll => {
            super::window_management::minimize_all_toplevels(state);
            true
        }
        ShortcutDisposition::RequestClose => {
            super::window_management::close_focused_toplevel(state);
            true
        }
        ShortcutDisposition::RequestToggleMaximize => {
            super::window_management::toggle_shell_maximize_focused_toplevel(state);
            true
        }
        ShortcutDisposition::RequestToggleFullscreen => {
            super::window_management::toggle_shell_fullscreen_focused_toplevel(state);
            true
        }
        ShortcutDisposition::RequestToggleWindowAlwaysOnTop => {
            super::window_management::toggle_always_on_top_focused_toplevel(state);
            true
        }
        ShortcutDisposition::RequestReleasePointer => {
            if let Some(frontend) = state.wayland.as_mut() {
                frontend.suspend_shortcuts_inhibit();
            }
            release_pointer_to_shell(state);
            true
        }
        ShortcutDisposition::RequestLock => {
            if let Some(authentication) = state.authentication.as_ref() {
                authentication.lock();
            }
            true
        }
        ShortcutDisposition::RequestVolumeUp => {
            if !adjust_ringing_volume(state, true)
                && let Some(controls) = state.system_controls.as_ref()
            {
                controls.volume_up();
            }
            true
        }
        ShortcutDisposition::RequestVolumeDown => {
            if !adjust_ringing_volume(state, false)
                && let Some(controls) = state.system_controls.as_ref()
            {
                controls.volume_down();
            }
            true
        }
        ShortcutDisposition::RequestMute => {
            if let Some(controls) = state.system_controls.as_ref() {
                controls.toggle_mute();
            }
            true
        }
        ShortcutDisposition::RequestBrightnessUp => {
            adjust_brightness_for_pointer_output(state, true);
            true
        }
        ShortcutDisposition::RequestBrightnessDown => {
            adjust_brightness_for_pointer_output(state, false);
            true
        }
        ShortcutDisposition::RequestNextKeyboardLayout => {
            cycle_keyboard_layout(state, true);
            true
        }
        ShortcutDisposition::RequestPreviousKeyboardLayout => {
            cycle_keyboard_layout(state, false);
            true
        }
        ShortcutDisposition::RequestOpenSettings => {
            state.queue_shell_action(super::super::wire::ShellAction::OpenSettings, None);
            true
        }
        ShortcutDisposition::Spawn {
            command,
            desktop_file_id,
        } => {
            state
                .pending_shortcut_launches
                .push_back(ShortcutTarget::Spawn {
                    command,
                    desktop_file_id,
                });
            true
        }
        ShortcutDisposition::SpawnSh(command) => {
            state
                .pending_shortcut_launches
                .push_back(ShortcutTarget::SpawnSh { command });
            true
        }
    }
}

fn cycle_keyboard_layout(state: &mut RuntimeState, forward: bool) {
    let Some(keyboard) = state
        .wayland
        .as_ref()
        .and_then(|frontend| frontend.seat.get_keyboard())
    else {
        return;
    };
    let active = keyboard.with_xkb_state(state, |mut context| {
        if forward {
            context.cycle_next_layout();
        } else {
            context.cycle_prev_layout();
        }
        context.xkb().lock().unwrap().active_layout().0 as usize
    });
    publish_active_keyboard_layout(state, active);
}

fn synchronize_active_keyboard_layout(
    state: &mut RuntimeState,
    keyboard: &KeyboardHandle<RuntimeState>,
) {
    let active = keyboard.with_xkb_state(state, |context| {
        context.xkb().lock().unwrap().active_layout().0 as usize
    });
    publish_active_keyboard_layout(state, active);
}

fn publish_active_keyboard_layout(state: &mut RuntimeState, active: usize) {
    let Some(frontend) = state.wayland.as_mut() else {
        return;
    };
    if frontend.active_keyboard_layout == active {
        return;
    }
    frontend.active_keyboard_layout = active;
    frontend.keyboard_configuration_changed = true;
    let name = frontend
        .keyboard_layout_names
        .get(active)
        .map(String::as_str)
        .unwrap_or("unknown");
    info!(
        layout_index = active,
        layout_name = name,
        "switched keyboard layout"
    );
}

/// Moves the pointer to the middle of the next (or previous) monitor and the
/// keyboard focus with it: to the window the pointer lands on, else to the
/// topmost window of that monitor. A client holding the pointer, such as a
/// game with it locked or confined, lets go first, as with `releasePointer`:
/// its lock comes back with the next click on it.
fn focus_adjacent_monitor(state: &mut RuntimeState, forward: bool) -> bool {
    let Some((output, landing)) = state
        .wayland
        .as_ref()
        .and_then(|frontend| frontend.adjacent_pointer_output(forward))
    else {
        return false;
    };
    if client_holds_pointer(state) {
        release_pointer_to_shell(state);
    }
    flutter_route::route_absolute_pointer_motion(state, landing, InputTime::now());
    let (shell_owns_scene, landed_on) = {
        let frontend = state.frontend_mut();
        let shell_owns_scene = frontend
            .input_layout
            .as_ref()
            .is_some_and(InputLayoutSnapshot::exclusive_shell);
        let landed_on = frontend
            .input_route(landing)
            .and_then(|route| route.window.clone());
        (shell_owns_scene, landed_on)
    };
    // An open overview or launcher keeps the keyboard; the pointer has moved.
    if !shell_owns_scene {
        super::window_management::focus_output(state, output, landed_on);
    }
    info!(output = output.0, forward, "moved focus to another monitor");
    true
}

/// Whether a client holds the pointer: an active lock or confinement, a grab,
/// or buttons still pressed on it.
fn client_holds_pointer(state: &RuntimeState) -> bool {
    let Some(frontend) = state.wayland.as_ref() else {
        return false;
    };
    let Some(pointer) = frontend.seat.get_pointer() else {
        return false;
    };
    if pointer.is_grabbed()
        || frontend.client_pointer_capture.is_some()
        || !frontend.wayland_pointer_buttons.is_empty()
    {
        return true;
    }
    pointer.current_focus().is_some_and(|surface| {
        with_pointer_constraint(&surface, &pointer, |constraint| {
            constraint.is_some_and(|constraint| constraint.is_active())
        })
    })
}

fn release_pointer_to_shell(state: &mut RuntimeState) {
    let Some(pointer) = state
        .wayland
        .as_ref()
        .and_then(|frontend| frontend.seat.get_pointer())
    else {
        return;
    };
    let focused_surface = pointer.current_focus();
    let released_window_id = focused_surface.as_ref().and_then(|surface| {
        state
            .wayland
            .as_ref()
            .and_then(|frontend| frontend.window_id_for_input_surface(surface))
    });
    let had_constraint = focused_surface.as_ref().is_some_and(|surface| {
        with_pointer_constraint(surface, &pointer, |constraint| {
            let Some(constraint) = constraint else {
                return false;
            };
            constraint.deactivate();
            true
        })
    });

    let (mut pressed_buttons, time) = {
        let frontend = state.frontend_mut();
        if let Some(window_id) = released_window_id {
            frontend.pointer_constraint_escape.release_window(window_id);
        }
        frontend.client_pointer_capture = None;
        frontend.client_pointer_buttons.clear();
        frontend.client_pointer_presses.clear();
        frontend.flutter_pointer_press = None;
        frontend.shell_window_grab_active = false;
        frontend.set_clipboard_drag_active(false);
        let mut pressed_buttons = std::mem::take(&mut frontend.wayland_pointer_buttons)
            .into_iter()
            .collect::<Vec<_>>();
        pressed_buttons.sort_unstable();
        frontend
            .retired_pointer_buttons
            .extend(pressed_buttons.iter().copied());
        frontend.update_cursor_image(CursorImageStatus::default_named());
        (pressed_buttons, InputTime::now())
    };

    let had_grab = pointer.is_grabbed();
    for button in pressed_buttons.drain(..) {
        pointer.button(
            state,
            &ButtonEvent {
                button,
                state: ButtonState::Released,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
    }
    if pointer.is_grabbed() {
        pointer.unset_grab(state, SERIAL_COUNTER.next_serial(), time);
    }
    if had_grab || !state.frontend().retired_pointer_buttons.is_empty() {
        pointer.frame(state);
    }
    state.scene_sync.mark_dirty();
    info!(
        window_id = ?released_window_id,
        had_constraint,
        had_grab,
        "released pointer capture until the client is clicked again"
    );
}

fn prepare_shell_overlay_action(
    state: &mut RuntimeState,
    position: Option<Point<f64, Logical>>,
) -> Option<i64> {
    let pointer = state
        .wayland
        .as_ref()
        .and_then(|frontend| frontend.seat.get_pointer());
    let focused_surface = pointer.as_ref().and_then(PointerHandle::current_focus);
    let released_constraint = match (pointer, focused_surface) {
        (Some(pointer), Some(surface)) => {
            with_pointer_constraint(&surface, &pointer, |constraint| {
                let Some(constraint) = constraint else {
                    return false;
                };
                if !constraint.is_active() {
                    return false;
                }
                constraint.deactivate();
                true
            })
        }
        _ => false,
    };
    if released_constraint {
        if let Some(frontend) = state.wayland.as_mut() {
            frontend.update_cursor_image(CursorImageStatus::default_named());
        }
        state.scene_sync.mark_dirty();
    }

    let pointer_monitor = state
        .wayland
        .as_ref()
        .and_then(WaylandFrontend::control_output_under_pointer)
        .map(|(_, monitor_id)| monitor_id);
    let touch_monitor = position.and_then(|position| {
        state
            .wayland
            .as_ref()?
            .outputs
            .iter()
            .find(|output| output.logical_geometry.to_f64().contains(position))
            .and_then(|output| i64::try_from(output.id.0).ok())
    });
    touch_monitor
        .or(pointer_monitor)
        .or_else(|| super::window_management::focused_workspace_window(state).map(|(_, id)| id))
        .or_else(|| {
            let frontend = state.wayland.as_ref()?;
            frontend
                .ticker_output
                .or_else(|| frontend.outputs.first().map(|output| output.id))
                .and_then(|output| i64::try_from(output.0).ok())
        })
}

fn adjust_brightness_for_pointer_output(state: &RuntimeState, increase: bool) {
    let Some((connector, monitor_id)) = state
        .wayland
        .as_ref()
        .and_then(WaylandFrontend::control_output_under_pointer)
    else {
        warn!("brightness shortcut has no output under the pointer");
        return;
    };
    let Some(controls) = state.system_controls.as_ref() else {
        return;
    };
    if increase {
        controls.brightness_up(connector.to_owned(), monitor_id);
    } else {
        controls.brightness_down(connector.to_owned(), monitor_id);
    }
}

fn process_flutter_keyboard_transition(
    state: &mut RuntimeState,
    keycode: Keycode,
    key_state: KeyState,
    time: InputTime,
) -> bool {
    let secure_locked = state.secure_session_locked();
    let keyboard = state
        .frontend()
        .seat
        .get_keyboard()
        .expect("seat has no keyboard");
    let consume_retired = {
        let frontend = state.frontend_mut();
        retired_key_consumes_transition(
            &mut frontend.retired_keyboard_keys,
            keycode.raw(),
            key_state,
        )
    };
    let secure_route_invalid = secure_locked
        && !matches!(
            keyboard.current_focus(),
            Some(super::focus::KeyboardFocusTarget::Flutter)
        );
    super::input_method::input_key(
        state,
        &keyboard,
        keycode,
        key_state,
        SERIAL_COUNTER.next_serial(),
        time,
        move |_, _, _| {
            if consume_retired || secure_route_invalid {
                FilterResult::Intercept(())
            } else {
                FilterResult::Forward
            }
        },
    );
    synchronize_active_keyboard_layout(state, &keyboard);
    true
}
