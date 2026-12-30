//! The shell keyboard typing through fcitx5.
//!
//! While fcitx serves the focused editor with its on-screen keyboard
//! interface, every shell keyboard key goes to fcitx's backend
//! (`crate::fcitx_keyboard`), which shows its candidates in the keyboard's
//! strip: a key reaching fcitx through the input method's keyboard grab would
//! send it back to its own popup. Keys go as a physical keyboard's would:
//! Shift and AltGr pressed around a key. fcitx hands a key it does not use
//! back to the editor.

use super::*;
use crate::fcitx_keyboard::{CONTROL_MASK, Key, KeyLayout, MOD5_MASK, SHIFT_MASK};
use crate::wire::KeyboardKeyPhase;

const LEFT_SHIFT: u32 = 42;

/// fcitx serves the focused editor and takes the shell keyboard's keys.
pub(super) fn takes_keys(state: &RuntimeState) -> bool {
    state.fcitx_keyboard.routes_keys() && state.frontend().serves_external_input_method()
}

/// Types `text` through fcitx; what no key of the layout types is committed
/// as it is.
///
/// fcitx takes a key's keysym, unless the active input method has a layout
/// of its own (`keyboard-ru`): then fcitx reads the keycode in that layout and
/// commits its character where the keysym differs, so the keys come from
/// that layout and the keysym is what Denial's own layout gives the key.
pub(super) fn type_text(
    state: &mut RuntimeState,
    keyboard: &KeyboardHandle<RuntimeState>,
    text: &str,
    time: InputTime,
) -> bool {
    state.fcitx_keyboard.set_shown(true);
    let own_layout = state.fcitx_keyboard.key_layout();
    let strokes = match &own_layout {
        Some(layout) => layout_strokes(layout, text),
        None => shell_text_key_strokes(state, keyboard, text)
            .into_iter()
            .collect(),
    };
    let keys: Option<Vec<_>> = strokes.and_then(|strokes| {
        text.chars()
            .zip(strokes)
            .map(|(character, stroke)| {
                let keysym = if own_layout.is_some() {
                    seat_keysym(state, keyboard, stroke)
                } else {
                    xkb::utf32_to_keysym(u32::from(character)).raw()
                };
                (keysym != 0).then_some((stroke, keysym))
            })
            .collect()
    });
    let Some(keys) = keys else {
        return state
            .frontend_mut()
            .commit_shell_keyboard_text(None, text)
            .unwrap_or(false);
    };
    let millis = time.millis();
    for (stroke, keysym) in keys {
        type_stroke(&state.fcitx_keyboard, stroke, keysym, millis);
    }
    true
}

/// A named shell keyboard key through fcitx, or `None` for a name no key
/// has. A character key types as text; Ctrl and Shift go along as modifiers.
pub(super) fn press_key(
    state: &mut RuntimeState,
    keyboard: &KeyboardHandle<RuntimeState>,
    key: &str,
    ctrl: bool,
    phase: &KeyboardKeyPhase,
    time: InputTime,
) -> Option<bool> {
    if !ctrl
        && matches!(phase, KeyboardKeyPhase::Tap)
        && let Some(character) = shell_key_character(key)
    {
        return Some(type_text(
            state,
            keyboard,
            character.encode_utf8(&mut [0; 4]),
            time,
        ));
    }
    let stroke = shell_named_key_stroke(state, keyboard, key)?;
    let keysym = named_keysym(key)?;
    let mut modifiers = 0;
    // The shell keyboard holds its Shift on the seat, past fcitx.
    if stroke.shift || keyboard.modifier_state().shift {
        modifiers |= SHIFT_MASK;
    }
    if ctrl {
        modifiers |= CONTROL_MASK;
    }
    let key = Key {
        keysym,
        keycode: stroke.evdev_keycode + XKB_KEYCODE_OFFSET,
        state: modifiers,
    };
    state.fcitx_keyboard.set_shown(true);
    let fcitx = &state.fcitx_keyboard;
    match phase {
        KeyboardKeyPhase::Tap => fcitx.tap(key, time.millis()),
        KeyboardKeyPhase::Pressed => fcitx.transition(key, false, time.millis()),
        KeyboardKeyPhase::Released => fcitx.transition(key, true, time.millis()),
    }
    Some(true)
}

/// One key, with Shift and AltGr pressed around it as it needs.
fn type_stroke(
    fcitx: &crate::fcitx_keyboard::FcitxKeyboard,
    stroke: ShellKeyStroke,
    keysym: u32,
    millis: u32,
) {
    let mut held = Vec::with_capacity(2);
    let mut modifiers = 0;
    if stroke.shift {
        held.push(Key {
            keysym: xkb::keysyms::KEY_Shift_L,
            keycode: LEFT_SHIFT + XKB_KEYCODE_OFFSET,
            state: 0,
        });
        modifiers |= SHIFT_MASK;
    }
    if let Some(evdev) = stroke.level3 {
        held.push(Key {
            keysym: xkb::keysyms::KEY_ISO_Level3_Shift,
            keycode: evdev + XKB_KEYCODE_OFFSET,
            state: modifiers,
        });
        modifiers |= MOD5_MASK;
    }
    for &key in &held {
        fcitx.transition(key, false, millis);
    }
    fcitx.tap(
        Key {
            keysym,
            keycode: stroke.evdev_keycode + XKB_KEYCODE_OFFSET,
            state: modifiers,
        },
        millis,
    );
    for &key in held.iter().rev() {
        fcitx.transition(key, true, millis);
    }
}

thread_local! {
    /// The key table of the last layout an fcitx input method typed in.
    static LAYOUT_KEYS: RefCell<Option<(KeyLayout, Option<ShellLayoutKeys>)>> =
        const { RefCell::new(None) };
}

/// The keys of an fcitx input method's own layout that type `text`, or
/// `None` when it lacks a character.
fn layout_strokes(layout: &KeyLayout, text: &str) -> Option<Vec<ShellKeyStroke>> {
    LAYOUT_KEYS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.as_ref().is_none_or(|(cached, _)| cached != layout) {
            let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
            let keys = xkb::Keymap::new_from_names(
                &context,
                "evdev",
                "pc105",
                &layout.0,
                &layout.1,
                None,
                xkb::KEYMAP_COMPILE_NO_FLAGS,
            )
            .map(|keymap| ShellLayoutKeys::new(&keymap, 0));
            if keys.is_none() {
                warn!(layout = %layout.0, variant = %layout.1, "fcitx names a layout XKB lacks");
            }
            *cache = Some((layout.clone(), keys));
        }
        let keys = cache.as_ref()?.1.as_ref()?;
        text.chars()
            .map(|character| keys.stroke(character))
            .collect()
    })
}

/// The keysym Denial's own layout gives a key: what a physical key reports.
fn seat_keysym(
    state: &mut RuntimeState,
    keyboard: &KeyboardHandle<RuntimeState>,
    stroke: ShellKeyStroke,
) -> u32 {
    keyboard.with_xkb_state(state, |context| {
        let xkb = context
            .xkb()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let layout = xkb.active_layout().0;
        // SAFETY: the keymap reference ends with this closure.
        let keymap = unsafe { xkb.keymap() };
        let level = u32::from(stroke.shift) + if stroke.level3.is_some() { 2 } else { 0 };
        keymap
            .key_get_syms_by_level(
                Keycode::new(stroke.evdev_keycode + XKB_KEYCODE_OFFSET),
                layout,
                level,
            )
            .first()
            .map_or(0, |keysym| keysym.raw())
    })
}

/// The keysym of a shell keyboard key name, as `shell_named_key_stroke`
/// knows them.
fn named_keysym(key: &str) -> Option<u32> {
    let name = match key {
        "Alt" => "Alt_L",
        "Backspace" => "BackSpace",
        "Enter" => "Return",
        "Space" => "space",
        "PageUp" => "Page_Up",
        "PageDown" => "Page_Down",
        name => name,
    };
    let keysym = match shell_key_character(name) {
        Some(character) => xkb::utf32_to_keysym(u32::from(character)),
        None => xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS),
    }
    .raw();
    (keysym != 0).then_some(keysym)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names_have_keysyms() {
        assert_eq!(named_keysym("Enter"), Some(xkb::keysyms::KEY_Return));
        assert_eq!(named_keysym("Backspace"), Some(xkb::keysyms::KEY_BackSpace));
        assert_eq!(named_keysym("Space"), Some(xkb::keysyms::KEY_space));
        assert_eq!(named_keysym("comma"), Some(xkb::keysyms::KEY_comma));
        assert_eq!(named_keysym("q"), Some(xkb::keysyms::KEY_q));
        assert_eq!(named_keysym("NoSuchKey"), None);
    }

    #[test]
    fn layouts_of_their_own_type_their_letters() {
        let russian = ("ru".to_owned(), String::new());
        let strokes = layout_strokes(&russian, "сР").expect("Russian has both");
        assert_eq!(strokes[0].evdev_keycode, 46);
        assert!(!strokes[0].shift);
        assert_eq!(strokes[1].evdev_keycode, 35);
        assert!(strokes[1].shift);
        assert_eq!(layout_strokes(&russian, "€").map(|_| ()), None);
    }
}
