//! Recording a shortcut: Settings asks for the next chord pressed instead of
//! having it typed. While the recorder listens, keys reach no app and no
//! shortcut, so Super and chords Denial already uses can be recorded too.
//! Shortcuts name physical keys, so the chord names the key pressed, whatever
//! the layout.

use std::collections::HashSet;

use super::{
    KEY_ESCAPE, KEY_LEFT_ALT, KEY_LEFT_CTRL, KEY_LEFT_META, KEY_LEFT_SHIFT, KEY_RIGHT_ALT,
    KEY_RIGHT_CTRL, KEY_RIGHT_META, KEY_RIGHT_SHIFT, Modifier, ShortcutEngine, canonical_chord,
    key_name, needs_modifier,
};

/// How a recording ended.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Recorded {
    /// The chord, as shortcuts store it.
    Chord(String),
    /// Escape alone: the user changed their mind.
    Cancelled,
}

/// What the recorder did with a key.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum RecorderKey {
    /// Not the recorder's: it goes where it would have gone.
    Pass,
    /// Taken, and the recorder still listens.
    Taken,
    /// Taken, and the recording is over.
    Done(Recorded),
}

#[derive(Default)]
pub(crate) struct ChordRecorder {
    listening: bool,
    /// Super is down and nothing else was pressed since: releasing it
    /// records Super alone.
    super_alone: bool,
    /// Keys whose press the recorder took. Their releases are taken too,
    /// after the recording as well, so nothing sees a release without its
    /// press.
    taken: HashSet<u32>,
}

impl ChordRecorder {
    pub(crate) fn listen(&mut self) {
        self.listening = true;
        self.super_alone = false;
    }

    pub(crate) fn stop(&mut self) {
        self.listening = false;
    }

    pub(crate) fn listening(&self) -> bool {
        self.listening
    }

    /// Takes a key transition `engine` has already observed, so its
    /// modifiers include this key.
    pub(crate) fn key(
        &mut self,
        engine: &ShortcutEngine,
        evdev_keycode: u32,
        pressed: bool,
    ) -> RecorderKey {
        let is_super = matches!(evdev_keycode, KEY_LEFT_META | KEY_RIGHT_META);
        if !pressed {
            if !self.taken.remove(&evdev_keycode) {
                return RecorderKey::Pass;
            }
            if self.listening && is_super && self.super_alone && engine.active_modifiers() == 0 {
                self.listening = false;
                return RecorderKey::Done(Recorded::Chord(
                    Modifier::Super.canonical_name().to_owned(),
                ));
            }
            return RecorderKey::Taken;
        }
        if !self.listening {
            return RecorderKey::Pass;
        }
        // The wheel and the middle button alone are no shortcut: they still
        // scroll and paste.
        if needs_modifier(evdev_keycode) && engine.active_modifiers() == 0 {
            return RecorderKey::Pass;
        }
        self.taken.insert(evdev_keycode);
        if is_super {
            self.super_alone = self
                .taken
                .iter()
                .all(|key| matches!(*key, KEY_LEFT_META | KEY_RIGHT_META));
            return RecorderKey::Taken;
        }
        self.super_alone = false;
        if matches!(
            evdev_keycode,
            KEY_LEFT_CTRL
                | KEY_RIGHT_CTRL
                | KEY_LEFT_ALT
                | KEY_RIGHT_ALT
                | KEY_LEFT_SHIFT
                | KEY_RIGHT_SHIFT
        ) {
            return RecorderKey::Taken;
        }
        let modifiers = engine.active_modifiers();
        if evdev_keycode == KEY_ESCAPE && modifiers == 0 {
            self.listening = false;
            return RecorderKey::Done(Recorded::Cancelled);
        }
        // A key shortcuts cannot name is ignored: the recorder waits on.
        let Some(key) = key_name(evdev_keycode) else {
            return RecorderKey::Taken;
        };
        self.listening = false;
        RecorderKey::Done(Recorded::Chord(canonical_chord(modifiers, &key)))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{BTN_SIDE, KEY_MIC_MUTE, WHEEL_DOWN, parse_key};
    use super::*;

    const KEY_F: u32 = 33;
    const KEY_Q: u32 = 16;
    // KEY_UNKNOWN: no name shortcuts can use.
    const KEY_UNKNOWN: u32 = 240;

    struct Keyboard {
        engine: ShortcutEngine,
        recorder: ChordRecorder,
    }

    impl Keyboard {
        fn new() -> Self {
            Self {
                engine: ShortcutEngine::default(),
                recorder: ChordRecorder::default(),
            }
        }

        fn key(&mut self, evdev_keycode: u32, pressed: bool) -> RecorderKey {
            self.engine.observe(evdev_keycode, pressed);
            self.recorder.key(&self.engine, evdev_keycode, pressed)
        }

        fn press(&mut self, evdev_keycode: u32) -> RecorderKey {
            self.key(evdev_keycode, true)
        }

        fn release(&mut self, evdev_keycode: u32) -> RecorderKey {
            self.key(evdev_keycode, false)
        }
    }

    fn chord(chord: &str) -> RecorderKey {
        RecorderKey::Done(Recorded::Chord(chord.to_owned()))
    }

    #[test]
    fn records_a_chord_and_takes_its_releases() {
        let mut keyboard = Keyboard::new();
        keyboard.recorder.listen();
        assert_eq!(keyboard.press(KEY_LEFT_META), RecorderKey::Taken);
        assert_eq!(keyboard.press(KEY_RIGHT_SHIFT), RecorderKey::Taken);
        assert_eq!(keyboard.press(KEY_F), chord("Super+Shift+F"));
        assert!(!keyboard.recorder.listening());
        assert_eq!(keyboard.release(KEY_F), RecorderKey::Taken);
        assert_eq!(keyboard.release(KEY_RIGHT_SHIFT), RecorderKey::Taken);
        assert_eq!(keyboard.release(KEY_LEFT_META), RecorderKey::Taken);
        assert_eq!(keyboard.press(KEY_F), RecorderKey::Pass);
    }

    #[test]
    fn records_a_chord_denial_already_uses() {
        let mut keyboard = Keyboard::new();
        keyboard.recorder.listen();
        keyboard.press(KEY_LEFT_META);
        assert_eq!(keyboard.press(KEY_Q), chord("Super+Q"));
    }

    #[test]
    fn records_the_wheel_and_the_side_buttons() {
        let mut keyboard = Keyboard::new();
        keyboard.recorder.listen();
        assert_eq!(keyboard.press(WHEEL_DOWN), RecorderKey::Pass);
        assert_eq!(keyboard.release(WHEEL_DOWN), RecorderKey::Pass);
        keyboard.press(KEY_LEFT_META);
        assert_eq!(keyboard.press(WHEEL_DOWN), chord("Super+WheelDown"));
        assert_eq!(keyboard.release(WHEEL_DOWN), RecorderKey::Taken);
        keyboard.release(KEY_LEFT_META);

        keyboard.recorder.listen();
        assert_eq!(keyboard.press(BTN_SIDE), chord("MouseBack"));
    }

    #[test]
    fn records_the_microphone_mute_key() {
        let mut keyboard = Keyboard::new();
        keyboard.recorder.listen();
        assert_eq!(keyboard.press(KEY_MIC_MUTE), chord("MicrophoneMute"));
        assert_eq!(keyboard.release(KEY_MIC_MUTE), RecorderKey::Taken);
    }

    #[test]
    fn records_super_alone() {
        let mut keyboard = Keyboard::new();
        keyboard.recorder.listen();
        assert_eq!(keyboard.press(KEY_LEFT_META), RecorderKey::Taken);
        assert_eq!(keyboard.release(KEY_LEFT_META), chord("Super"));
    }

    #[test]
    fn super_with_another_modifier_is_no_tap() {
        let mut keyboard = Keyboard::new();
        keyboard.recorder.listen();
        keyboard.press(KEY_LEFT_META);
        keyboard.press(KEY_LEFT_CTRL);
        keyboard.release(KEY_LEFT_CTRL);
        assert_eq!(keyboard.release(KEY_LEFT_META), RecorderKey::Taken);
        assert!(keyboard.recorder.listening());
    }

    #[test]
    fn escape_alone_cancels_and_with_a_modifier_records() {
        let mut keyboard = Keyboard::new();
        keyboard.recorder.listen();
        assert_eq!(
            keyboard.press(KEY_ESCAPE),
            RecorderKey::Done(Recorded::Cancelled)
        );
        keyboard.release(KEY_ESCAPE);
        keyboard.recorder.listen();
        keyboard.press(KEY_LEFT_META);
        assert_eq!(keyboard.press(KEY_ESCAPE), chord("Super+Escape"));
    }

    #[test]
    fn a_key_shortcuts_cannot_name_is_ignored() {
        let mut keyboard = Keyboard::new();
        keyboard.recorder.listen();
        assert_eq!(keyboard.press(KEY_UNKNOWN), RecorderKey::Taken);
        assert!(keyboard.recorder.listening());
        assert_eq!(keyboard.release(KEY_UNKNOWN), RecorderKey::Taken);
    }

    #[test]
    fn a_key_held_before_listening_is_released_as_usual() {
        let mut keyboard = Keyboard::new();
        assert_eq!(keyboard.press(KEY_F), RecorderKey::Pass);
        keyboard.recorder.listen();
        assert_eq!(keyboard.release(KEY_F), RecorderKey::Pass);
        assert!(keyboard.recorder.listening());
    }

    #[test]
    fn every_named_key_reads_back_as_itself() {
        for keycode in 0..256 {
            if let Some(name) = key_name(keycode) {
                assert_eq!(
                    parse_key(&name).map(|(code, _)| code),
                    Some(keycode),
                    "{name}"
                );
            }
        }
        assert_eq!(key_name(KEY_Q).as_deref(), Some("Q"));
        assert_eq!(key_name(11).as_deref(), Some("0"));
        assert_eq!(key_name(183).as_deref(), Some("F13"));
    }
}
