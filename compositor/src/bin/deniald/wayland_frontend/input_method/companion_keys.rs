//! Keys the input method hands back through its virtual keyboard.
//!
//! fcitx hands back a shell keyboard key it does not use as a press and an
//! immediate release, then sends the shell keyboard's own release again. It
//! never sends Ctrl, Shift or AltGr for such a key: they ride in the key's
//! state on fcitx's D-Bus call, and it releases a Shift the shell keyboard
//! holds before the key it holds Shift for arrives. So the modifiers come
//! from what the shell keyboard sent, around the key; fcitx's copy of a
//! modifier key and the repeated release go nowhere.

use crate::fcitx_keyboard::SentKey;

/// What to do with one key the virtual keyboard sends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CompanionKey {
    Drop,
    Forward {
        /// X11 modifier mask to announce before the key.
        mask: Option<u32>,
        /// Put the seat's own modifiers back after the key.
        restore: bool,
    },
}

const PLAIN: CompanionKey = CompanionKey::Forward {
    mask: None,
    restore: false,
};

#[derive(Debug, Default)]
pub(super) struct CompanionKeys {
    held: Vec<Held>,
    /// Shell keyboard keys the client already has up: another release of
    /// one is fcitx's repeat.
    up: Vec<u32>,
}

#[derive(Clone, Copy, Debug)]
struct Held {
    keycode: u32,
    masked: bool,
    shell: bool,
}

impl CompanionKeys {
    /// A press of `keycode`; `sent` is the shell keyboard key it hands back,
    /// when it is one.
    pub(super) fn press(&mut self, keycode: u32, sent: Option<SentKey>) -> CompanionKey {
        self.up.retain(|&up| up != keycode);
        self.held.retain(|held| held.keycode != keycode);
        if sent.is_some_and(|sent| sent.modifier) {
            self.up.push(keycode);
            return CompanionKey::Drop;
        }
        let mask = sent.map(|sent| sent.state).filter(|&state| state != 0);
        self.held.push(Held {
            keycode,
            masked: mask.is_some(),
            shell: sent.is_some(),
        });
        CompanionKey::Forward {
            mask,
            restore: false,
        }
    }

    pub(super) fn release(&mut self, keycode: u32) -> CompanionKey {
        if let Some(at) = self.held.iter().position(|held| held.keycode == keycode) {
            let held = self.held.swap_remove(at);
            if held.shell {
                self.up.push(keycode);
            }
            return CompanionKey::Forward {
                mask: None,
                restore: held.masked,
            };
        }
        if self.up.contains(&keycode) {
            return CompanionKey::Drop;
        }
        PLAIN
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fcitx_keyboard::{CONTROL_MASK, SHIFT_MASK};

    const SHIFT: u32 = 42;
    const A: u32 = 30;

    fn sent(state: u32, modifier: bool) -> Option<SentKey> {
        Some(SentKey { state, modifier })
    }

    #[test]
    fn shift_from_the_shell_keyboard_rides_on_the_key() {
        let mut keys = CompanionKeys::default();
        // What fcitx 5.1 sent for the shell keyboard's Shift+a.
        assert_eq!(keys.press(SHIFT, sent(0, true)), CompanionKey::Drop);
        assert_eq!(keys.release(SHIFT), CompanionKey::Drop);
        assert_eq!(
            keys.press(A, sent(SHIFT_MASK, false)),
            CompanionKey::Forward {
                mask: Some(SHIFT_MASK),
                restore: false
            }
        );
        assert_eq!(
            keys.release(A),
            CompanionKey::Forward {
                mask: None,
                restore: true
            }
        );
        assert_eq!(keys.release(A), CompanionKey::Drop);
        assert_eq!(keys.release(SHIFT), CompanionKey::Drop);
    }

    #[test]
    fn ctrl_from_the_shell_keyboard_rides_on_the_key() {
        let mut keys = CompanionKeys::default();
        assert_eq!(
            keys.press(46, sent(CONTROL_MASK, false)),
            CompanionKey::Forward {
                mask: Some(CONTROL_MASK),
                restore: false
            }
        );
    }

    #[test]
    fn a_plain_shell_key_loses_only_its_repeated_release() {
        let mut keys = CompanionKeys::default();
        assert_eq!(keys.press(14, sent(0, false)), PLAIN);
        assert_eq!(keys.release(14), PLAIN);
        assert_eq!(keys.release(14), CompanionKey::Drop);
        assert_eq!(keys.press(14, sent(0, false)), PLAIN);
        assert_eq!(keys.release(14), PLAIN);
    }

    #[test]
    fn physical_keys_pass_as_they_come() {
        let mut keys = CompanionKeys::default();
        assert_eq!(keys.press(A, None), PLAIN);
        assert_eq!(keys.release(A), PLAIN);
        // A key pressed before the grab began still gets its release.
        assert_eq!(keys.release(A), PLAIN);
    }
}
