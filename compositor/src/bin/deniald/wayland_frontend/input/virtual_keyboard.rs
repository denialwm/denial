//! Virtual keyboards (`zwp_virtual_keyboard_v1`) of programs such as wtype.
//!
//! The input method's own virtual keyboard stays in `input_method.rs`. Any
//! other program on Denial's session socket that is not sandboxed may make
//! one only while the user has turned on the automation protocols in
//! Settings (`automation.protocols`, off by default).
//!
//! Such a program sends key codes of a keymap of its own: wtype makes one
//! holding just the characters it types. Denial does not switch the seat to
//! it, which would retire the keys held and the modifiers locked on the real
//! keyboards. It reads each key in the program's keymap and types it through
//! the active layout, as its on-screen keyboard does: the key takes the
//! physical route, so focus, grabs and shortcuts apply, with Shift or AltGr
//! held for it when the layout needs them. A character the layout lacks, or
//! keeps on its AltGr level while no input method composes, goes to the
//! focused editor as text; where no editor takes text it is dropped. The
//! modifiers a program sets with `modifiers` hold the left Shift, Control,
//! Alt and Super keys. A program that sends `no_keymap` types with the
//! seat's own key codes.
//!
//! Presses stop the moment the switch goes off, and while the session is
//! locked. Releases of keys Denial pressed always pass, and a keyboard that
//! goes away releases what it holds, so no key stays down.

use std::collections::{BTreeSet, HashMap};
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;

use smithay::reexports::wayland_protocols_misc::zwp_virtual_keyboard_v1::server::zwp_virtual_keyboard_v1::{
    self, ZwpVirtualKeyboardV1,
};
use smithay::reexports::wayland_server::Client;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_keyboard::KeymapFormat;
use tracing::debug;

use super::super::security_context;
use super::emulated;
use super::*;

/// Program keyboards at once, for every program together.
const MAX_KEYBOARDS: usize = 16;
const MAX_KEYMAP_BYTES: u32 = 1_048_576;
const MAX_KEYCODE: u32 = 0x2ff;
const LEFT_SHIFT: u32 = 42;
/// The keys a program's `modifiers` hold, by modifier name. Every layout
/// keeps them in place.
const MODIFIER_KEYS: [(&str, u32); 4] = [
    (xkb::MOD_NAME_SHIFT, LEFT_SHIFT),
    (xkb::MOD_NAME_CTRL, 29),
    (xkb::MOD_NAME_ALT, 56),
    (xkb::MOD_NAME_LOGO, 125),
];

/// Every program keyboard, by its resource.
#[derive(Default)]
pub(in super::super) struct VirtualKeyboards {
    keyboards: HashMap<ObjectId, ProgramKeyboard>,
}

#[derive(Default)]
struct ProgramKeyboard {
    /// None until the program sends its keymap.
    keymap: Option<Keymap>,
    /// What each of its keys pressed, by the program's key code.
    held: HashMap<u32, Pressed>,
    /// The modifier keys its `modifiers` hold, as evdev codes.
    modifiers: BTreeSet<u32>,
}

enum Keymap {
    /// `no_keymap`: its key codes are the seat's.
    Seat,
    /// Its own keymap, in the state its keys and `modifiers` left it.
    Own(xkb::State),
}

/// A key Denial holds for a program, with the Shift and AltGr it pressed
/// for it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Pressed {
    evdev_keycode: u32,
    shift: bool,
    level3: Option<u32>,
}

/// What one key of a program's keymap does on the seat.
#[derive(Debug, Eq, PartialEq)]
enum Typed {
    Key(ShellKeyStroke),
    /// Text for the focused editor, and the key the layout has for it, if
    /// any, where no editor takes text.
    Text(String, Option<ShellKeyStroke>),
    Nothing,
}

impl VirtualKeyboards {
    /// Whether `client` may make a keyboard now; adds it when it may.
    pub(in super::super) fn admit(
        &mut self,
        automation_on: bool,
        client: &Client,
        resource: &ZwpVirtualKeyboardV1,
    ) -> bool {
        let admitted = automation_on
            && security_context::is_public_session_client(client)
            && self.keyboards.len() < MAX_KEYBOARDS;
        if admitted {
            info!("a program made a virtual keyboard");
            self.keyboards
                .insert(resource.id(), ProgramKeyboard::default());
        }
        admitted
    }
}

pub(in super::super) fn request(
    state: &mut RuntimeState,
    resource: &ZwpVirtualKeyboardV1,
    request: zwp_virtual_keyboard_v1::Request,
) {
    let id = resource.id();
    let Some(ready) = state
        .frontend()
        .virtual_keyboards
        .keyboards
        .get(&id)
        .map(|keyboard| keyboard.keymap.is_some())
    else {
        return;
    };
    match request {
        zwp_virtual_keyboard_v1::Request::Keymap { format, fd, size } => {
            match read_keymap(format, fd, size) {
                Ok(keymap) => {
                    if let Some(keyboard) = state
                        .frontend_mut()
                        .virtual_keyboards
                        .keyboards
                        .get_mut(&id)
                    {
                        keyboard.keymap = Some(keymap);
                    }
                }
                Err(reason) => {
                    resource.post_error(zwp_virtual_keyboard_v1::Error::NoKeymap, reason);
                }
            }
        }
        zwp_virtual_keyboard_v1::Request::Key {
            time: _,
            key,
            state: key_state,
        } => {
            if !ready {
                resource.post_error(
                    zwp_virtual_keyboard_v1::Error::NoKeymap,
                    "virtual-keyboard key event arrived before its keymap",
                );
                return;
            }
            if key > MAX_KEYCODE {
                debug!(key, "discarding out-of-range virtual-keyboard keycode");
                return;
            }
            // A client stamps its requests on a clock of its own.
            let time = InputTime::now();
            match key_state {
                0 => release(state, &id, key, time),
                1 => press(state, &id, key, time),
                _ => debug!(key_state, "discarding invalid virtual-keyboard key state"),
            }
        }
        zwp_virtual_keyboard_v1::Request::Modifiers {
            mods_depressed,
            mods_latched,
            mods_locked,
            group,
        } => {
            if !ready {
                resource.post_error(
                    zwp_virtual_keyboard_v1::Error::NoKeymap,
                    "virtual-keyboard modifiers arrived before its keymap",
                );
                return;
            }
            modifiers(
                state,
                &id,
                (mods_depressed, mods_latched, mods_locked, group),
            );
        }
        zwp_virtual_keyboard_v1::Request::Destroy => {}
        _ => unreachable!(),
    }
}

/// The keyboard went away: what it holds is released.
pub(in super::super) fn destroyed(state: &mut RuntimeState, resource: &ZwpVirtualKeyboardV1) {
    let Some(keyboard) = state
        .frontend_mut()
        .virtual_keyboards
        .keyboards
        .remove(&resource.id())
    else {
        return;
    };
    let time = InputTime::now();
    for pressed in keyboard.held.into_values() {
        release_key(state, pressed, time);
    }
    for evdev in keyboard.modifiers.into_iter().rev() {
        transition(state, evdev, KeyState::Released, time);
    }
}

/// Reads a program's keymap. pread, not mmap: a client that shrinks its
/// file under a mapping would stop Denial with SIGBUS, and a pipe fails at
/// once instead of blocking.
fn read_keymap(format: u32, fd: OwnedFd, size: u32) -> Result<Keymap, &'static str> {
    if format == u32::from(KeymapFormat::NoKeymap) {
        return Ok(Keymap::Seat);
    }
    if format != u32::from(KeymapFormat::XkbV1) || size == 0 || size > MAX_KEYMAP_BYTES {
        return Err("invalid virtual-keyboard keymap");
    }
    let file = std::fs::File::from(fd);
    if !file
        .metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() >= u64::from(size))
    {
        return Err("virtual-keyboard keymap is not a file of its size");
    }
    let mut text = vec![0; size as usize];
    file.read_exact_at(&mut text, 0)
        .map_err(|_| "could not read the virtual-keyboard keymap")?;
    while text.last() == Some(&0) {
        text.pop();
    }
    let text = String::from_utf8(text).map_err(|_| "virtual-keyboard keymap is not text")?;
    compile_keymap(text)
        .map(|keymap| Keymap::Own(xkb::State::new(&keymap)))
        .ok_or("could not compile the virtual-keyboard keymap")
}

fn compile_keymap(text: String) -> Option<xkb::Keymap> {
    // Default include paths: wtype's keymap includes the "complete" types
    // and compatibility.
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    xkb::Keymap::new_from_string(
        &context,
        text,
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
}

fn seat_keyboard(state: &RuntimeState) -> KeyboardHandle<RuntimeState> {
    state
        .frontend()
        .seat
        .get_keyboard()
        .expect("seat has no keyboard")
}

fn press(state: &mut RuntimeState, id: &ObjectId, key: u32, time: InputTime) {
    let Some(keyboard) = state.frontend_mut().virtual_keyboards.keyboards.get_mut(id) else {
        return;
    };
    let code = Keycode::new(key + XKB_KEYCODE_OFFSET);
    let symbol = match keyboard.keymap.as_mut() {
        Some(Keymap::Own(own)) => {
            let symbol = own.key_get_one_sym(code);
            own.update_key(code, xkb::KeyDirection::Down);
            Some(symbol)
        }
        Some(Keymap::Seat) => None,
        None => return,
    };
    if keyboard.held.contains_key(&key) || !emulated::automation_allowed(state) {
        return;
    }
    let seat = seat_keyboard(state);
    let typed = match symbol {
        None => Typed::Key(ShellKeyStroke {
            evdev_keycode: key,
            shift: false,
            level3: None,
        }),
        Some(symbol) => typed(state, &seat, symbol),
    };
    let stroke = match typed {
        Typed::Key(stroke) => stroke,
        Typed::Text(text, stroke) => {
            if state
                .frontend_mut()
                .commit_shell_keyboard_text(None, &text)
                .is_some()
            {
                return;
            }
            let Some(stroke) = stroke else {
                debug!(%text, "dropped a program's character: the layout lacks it and no editor takes text");
                return;
            };
            stroke
        }
        Typed::Nothing => {
            debug!("dropped a program's key: no key of the active layout gives it");
            return;
        }
    };
    if let Some(pressed) = press_key(state, &seat, stroke, time)
        && let Some(keyboard) = state.frontend_mut().virtual_keyboards.keyboards.get_mut(id)
    {
        keyboard.held.insert(key, pressed);
    }
}

fn release(state: &mut RuntimeState, id: &ObjectId, key: u32, time: InputTime) {
    let Some(keyboard) = state.frontend_mut().virtual_keyboards.keyboards.get_mut(id) else {
        return;
    };
    if let Some(Keymap::Own(own)) = keyboard.keymap.as_mut() {
        own.update_key(
            Keycode::new(key + XKB_KEYCODE_OFFSET),
            xkb::KeyDirection::Up,
        );
    }
    if let Some(pressed) = keyboard.held.remove(&key) {
        release_key(state, pressed, time);
    }
}

/// The modifier keys follow the program's `modifiers`: pressed only while
/// it may type, released always.
fn modifiers(
    state: &mut RuntimeState,
    id: &ObjectId,
    (depressed, latched, locked, group): (u32, u32, u32, u32),
) {
    let Some(keyboard) = state.frontend_mut().virtual_keyboards.keyboards.get_mut(id) else {
        return;
    };
    let wanted = match keyboard.keymap.as_mut() {
        Some(Keymap::Own(own)) => {
            own.update_mask(depressed, latched, locked, 0, 0, group);
            modifier_keys(&own.get_keymap(), depressed | latched)
        }
        Some(Keymap::Seat) => {
            let seat = seat_keyboard(state);
            seat.with_xkb_state(state, |context| {
                let xkb = context
                    .xkb()
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                // SAFETY: the keymap is borrowed only while the XKB mutex is held.
                modifier_keys(unsafe { xkb.keymap() }, depressed | latched)
            })
        }
        None => return,
    };
    let held = std::mem::take(
        &mut state
            .frontend_mut()
            .virtual_keyboards
            .keyboards
            .get_mut(id)
            .expect("looked up above")
            .modifiers,
    );
    let time = InputTime::now();
    let allowed = emulated::automation_allowed(state);
    let seat = seat_keyboard(state);
    let mut kept = BTreeSet::new();
    for &evdev in held.difference(&wanted) {
        transition(state, evdev, KeyState::Released, time);
    }
    for &evdev in &wanted {
        if held.contains(&evdev) {
            kept.insert(evdev);
        } else if allowed
            && !seat
                .pressed_keys()
                .contains(&Keycode::new(evdev + XKB_KEYCODE_OFFSET))
        {
            transition(state, evdev, KeyState::Pressed, time);
            kept.insert(evdev);
        }
    }
    if let Some(keyboard) = state.frontend_mut().virtual_keyboards.keyboards.get_mut(id) {
        keyboard.modifiers = kept;
    }
}

/// The modifier keys `mask` holds, in `keymap`'s modifier indices.
fn modifier_keys(keymap: &xkb::Keymap, mask: u32) -> BTreeSet<u32> {
    MODIFIER_KEYS
        .iter()
        .filter(|(name, _)| {
            1_u32
                .checked_shl(keymap.mod_get_index(*name))
                .is_some_and(|bit| mask & bit != 0)
        })
        .map(|&(_, evdev)| evdev)
        .collect()
}

/// What `symbol` does on the seat. A character goes as the key the active
/// layout types it with, or as text (`goes_as_text`). Return, the arrows,
/// the modifiers themselves and the like go as the key that gives them
/// unmodified.
fn typed(
    state: &mut RuntimeState,
    seat: &KeyboardHandle<RuntimeState>,
    symbol: xkb::Keysym,
) -> Typed {
    let character =
        char::from_u32(xkb::keysym_to_utf32(symbol)).filter(|character| !character.is_control());
    let Some(character) = character else {
        return seat_key(state, seat, symbol).map_or(Typed::Nothing, Typed::Key);
    };
    let text = character.to_string();
    let stroke = shell_text_key_strokes(state, seat, &text).pop().flatten();
    // The program's `modifiers` and modifier keys are down on the seat, as
    // any the user holds.
    let modifiers = seat.modifier_state();
    let modifiers_down = modifiers.ctrl
        || modifiers.alt
        || modifiers.logo
        || state.native_escape_shortcut.super_held();
    let input_method_composes = state.frontend().serves_external_input_method();
    match stroke {
        _ if goes_as_text(stroke, modifiers_down, input_method_composes) => {
            Typed::Text(text, stroke)
        }
        Some(stroke) => Typed::Key(stroke),
        None => Typed::Nothing,
    }
}

/// As on Denial's on-screen keyboard: a character the layout lacks, or
/// keeps on its AltGr level while no input method composes, goes as text,
/// so clients with key maps of their own get the exact character. Never
/// with modifiers down: those want the key, for shortcuts.
fn goes_as_text(
    stroke: Option<ShellKeyStroke>,
    modifiers_down: bool,
    input_method_composes: bool,
) -> bool {
    !modifiers_down && stroke.is_none_or(|stroke| stroke.level3.is_some() && !input_method_composes)
}

/// The key that gives `symbol` with no modifier in the active layout.
fn seat_key(
    state: &mut RuntimeState,
    seat: &KeyboardHandle<RuntimeState>,
    symbol: xkb::Keysym,
) -> Option<ShellKeyStroke> {
    seat.with_xkb_state(state, |context| {
        let xkb = context
            .xkb()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let layout = xkb.active_layout().0;
        // SAFETY: the keymap is borrowed only while the XKB mutex is held.
        unmodified_key(unsafe { xkb.keymap() }, layout, symbol)
    })
}

fn unmodified_key(
    keymap: &xkb::Keymap,
    layout: xkb::LayoutIndex,
    symbol: xkb::Keysym,
) -> Option<ShellKeyStroke> {
    (keymap.min_keycode().raw().max(XKB_KEYCODE_OFFSET)..=keymap.max_keycode().raw())
        .find(|&raw| {
            keymap
                .key_get_syms_by_level(Keycode::new(raw), layout, 0)
                .contains(&symbol)
        })
        .map(|raw| ShellKeyStroke {
            evdev_keycode: raw - XKB_KEYCODE_OFFSET,
            shift: false,
            level3: None,
        })
}

/// Presses `stroke`'s key, after Shift and AltGr when it needs them and
/// they are not down. None when another input source holds the key.
fn press_key(
    state: &mut RuntimeState,
    seat: &KeyboardHandle<RuntimeState>,
    stroke: ShellKeyStroke,
    time: InputTime,
) -> Option<Pressed> {
    let held = |evdev: u32| {
        seat.pressed_keys()
            .contains(&Keycode::new(evdev + XKB_KEYCODE_OFFSET))
    };
    if held(stroke.evdev_keycode) {
        debug!(
            keycode = stroke.evdev_keycode,
            "ignored a program's key already held by another input source"
        );
        return None;
    }
    let shift = stroke.shift && !seat.modifier_state().shift && !held(LEFT_SHIFT);
    let level3 = stroke.level3.filter(|&evdev| !held(evdev));
    if shift {
        transition(state, LEFT_SHIFT, KeyState::Pressed, time);
    }
    if let Some(level3) = level3 {
        transition(state, level3, KeyState::Pressed, time);
    }
    transition(state, stroke.evdev_keycode, KeyState::Pressed, time);
    Some(Pressed {
        evdev_keycode: stroke.evdev_keycode,
        shift,
        level3,
    })
}

fn release_key(state: &mut RuntimeState, pressed: Pressed, time: InputTime) {
    transition(state, pressed.evdev_keycode, KeyState::Released, time);
    if let Some(level3) = pressed.level3 {
        transition(state, level3, KeyState::Released, time);
    }
    if pressed.shift {
        transition(state, LEFT_SHIFT, KeyState::Released, time);
    }
}

fn transition(state: &mut RuntimeState, evdev: u32, key_state: KeyState, time: InputTime) {
    process_keyboard_transition(
        state,
        Keycode::new(evdev + XKB_KEYCODE_OFFSET),
        key_state,
        time,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn us() -> xkb::Keymap {
        xkb::Keymap::new_from_names(
            &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            "evdev",
            "pc105",
            "us",
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .expect("the keymap compiles")
    }

    /// A keymap as wtype writes one: each character it types on a key of
    /// its own, the "complete" types and compatibility included.
    fn wtype_keymap() -> xkb::Keymap {
        compile_keymap(
            "xkb_keymap {\n\
             xkb_keycodes \"(unnamed)\" {\n\
             minimum = 8;\nmaximum = 12;\n\
             <K1> = 9;\n<K2> = 10;\n<K3> = 11;\n\
             };\n\
             xkb_types \"(unnamed)\" { include \"complete\" };\n\
             xkb_compatibility \"(unnamed)\" { include \"complete\" };\n\
             xkb_symbols \"(unnamed)\" {\n\
             key <K1> {[ H ]};\n\
             key <K2> {[ Return ]};\n\
             key <K3> {[ U1F600 ]};\n\
             };\n\
             };\n"
                .to_owned(),
        )
        .expect("the program's keymap compiles")
    }

    #[test]
    fn a_program_key_reads_in_its_own_keymap() {
        let state = xkb::State::new(&wtype_keymap());
        let symbol = |code: u32| state.key_get_one_sym(Keycode::new(code + XKB_KEYCODE_OFFSET));
        assert_eq!(symbol(1).raw(), xkb::keysyms::KEY_H);
        assert_eq!(symbol(2).raw(), xkb::keysyms::KEY_Return);
        assert_eq!(xkb::keysym_to_utf32(symbol(3)), 0x1f600);
    }

    #[test]
    fn named_keys_come_from_the_layout_unmodified() {
        let keymap = us();
        let key = |symbol: u32| {
            unmodified_key(&keymap, 0, xkb::Keysym::new(symbol)).map(|stroke| stroke.evdev_keycode)
        };
        assert_eq!(key(xkb::keysyms::KEY_Return), Some(28));
        assert_eq!(key(xkb::keysyms::KEY_Control_L), Some(29));
        assert_eq!(key(xkb::keysyms::KEY_Left), Some(105));
        assert_eq!(key(xkb::keysyms::KEY_h), Some(35));
        // Only on the Shift level.
        assert_eq!(key(xkb::keysyms::KEY_H), None);
    }

    fn keymap_file(text: &str) -> OwnedFd {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "denial-virtual-keyboard-{}-{}.xkb",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::write(&path, text).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        file.into()
    }

    const WTYPE_KEYMAP: &str = "xkb_keymap {\n\
         xkb_keycodes \"(unnamed)\" { minimum = 8; maximum = 9; <K1> = 9; };\n\
         xkb_types \"(unnamed)\" { include \"complete\" };\n\
         xkb_compatibility \"(unnamed)\" { include \"complete\" };\n\
         xkb_symbols \"(unnamed)\" { key <K1> {[ e ]}; };\n\
         };\n\0";

    #[test]
    fn a_keymap_is_read_from_its_file_and_never_from_a_pipe() {
        let xkb_v1 = u32::from(KeymapFormat::XkbV1);
        let size = WTYPE_KEYMAP.len() as u32;
        let Ok(Keymap::Own(state)) = read_keymap(xkb_v1, keymap_file(WTYPE_KEYMAP), size) else {
            panic!("the keymap reads");
        };
        assert_eq!(
            state.key_get_one_sym(Keycode::new(9)).raw(),
            xkb::keysyms::KEY_e
        );
        // A size past the file's end, which mmap would turn into SIGBUS.
        assert!(read_keymap(xkb_v1, keymap_file(WTYPE_KEYMAP), size + 4096).is_err());
        // A pipe fails at once instead of blocking.
        let (reader, _writer) = std::io::pipe().unwrap();
        assert!(read_keymap(xkb_v1, reader.into(), size).is_err());
        assert!(read_keymap(xkb_v1, keymap_file("not a keymap\0"), 13).is_err());
        assert!(read_keymap(xkb_v1, keymap_file(WTYPE_KEYMAP), 0).is_err());
        let no_keymap = u32::from(KeymapFormat::NoKeymap);
        assert!(matches!(
            read_keymap(no_keymap, keymap_file(""), 0),
            Ok(Keymap::Seat)
        ));
    }

    #[test]
    fn characters_go_as_text_where_the_layout_cannot_type_them_plainly() {
        let plain = Some(ShellKeyStroke {
            evdev_keycode: 18,
            shift: true,
            level3: None,
        });
        let altgr = Some(ShellKeyStroke {
            evdev_keycode: 18,
            shift: false,
            level3: Some(100),
        });
        assert!(!goes_as_text(plain, false, false));
        assert!(goes_as_text(None, false, false));
        assert!(goes_as_text(altgr, false, false));
        // An input method composing types AltGr characters as keys.
        assert!(!goes_as_text(altgr, false, true));
        // Modifiers down want keys, for shortcuts.
        assert!(!goes_as_text(None, true, false));
        assert!(!goes_as_text(altgr, true, false));
    }

    #[test]
    fn modifiers_hold_their_left_keys() {
        let keymap = wtype_keymap();
        let bit = |name: &str| 1 << keymap.mod_get_index(name);
        assert_eq!(modifier_keys(&keymap, 0), BTreeSet::new());
        assert_eq!(
            modifier_keys(&keymap, bit(xkb::MOD_NAME_CTRL) | bit(xkb::MOD_NAME_SHIFT)),
            BTreeSet::from([29, LEFT_SHIFT])
        );
        assert_eq!(
            modifier_keys(&keymap, bit(xkb::MOD_NAME_LOGO) | bit(xkb::MOD_NAME_ALT)),
            BTreeSet::from([56, 125])
        );
        // Caps Lock and Num Lock hold no key.
        assert_eq!(
            modifier_keys(&keymap, bit(xkb::MOD_NAME_CAPS) | bit(xkb::MOD_NAME_NUM)),
            BTreeSet::new()
        );
    }
}
