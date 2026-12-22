//! `settings.shortcuts.record`: Settings asks for the chord the user presses
//! next, so a shortcut is set by pressing it rather than typing its name.
//!
//! A recording starts only while the process that asks has keyboard focus,
//! and ends when focus moves to another process, when the session locks,
//! and when the client stops waiting. The recorder in `native_shortcut`
//! takes the keys; VT switching and the emergency exit stay Denial's.

use tracing::info;

use super::WaylandFrontend;
use crate::native_shortcut::{ChordRecorder, NativeEscapeShortcut, Recorded, RecorderKey};
use crate::output_control::{PendingShortcutRecording, ShortcutRecordingOutcome};

#[derive(Default)]
pub(super) struct ShortcutRecording {
    recorder: ChordRecorder,
    request: Option<PendingShortcutRecording>,
    /// The process with keyboard focus, as of the last focus change.
    focused_process: Option<libc::pid_t>,
}

impl ShortcutRecording {
    pub(super) fn listening(&self) -> bool {
        self.recorder.listening()
    }

    /// Takes a key transition `engine` has already observed, while a
    /// recording listens or for the releases of the keys it took. True when
    /// the key goes nowhere else.
    pub(super) fn take_key(
        &mut self,
        engine: &NativeEscapeShortcut,
        evdev_keycode: u32,
        pressed: bool,
        locked: bool,
    ) -> bool {
        if self.recorder.listening()
            && (locked
                || self
                    .request
                    .as_ref()
                    .is_none_or(PendingShortcutRecording::abandoned))
        {
            self.finish(ShortcutRecordingOutcome::Cancelled);
        }
        match self.recorder.key(engine, evdev_keycode, pressed) {
            RecorderKey::Pass => false,
            RecorderKey::Taken => true,
            RecorderKey::Done(recorded) => {
                self.finish(match recorded {
                    Recorded::Chord(chord) => ShortcutRecordingOutcome::Recorded(chord),
                    Recorded::Cancelled => ShortcutRecordingOutcome::Cancelled,
                });
                true
            }
        }
    }

    fn finish(&mut self, outcome: ShortcutRecordingOutcome) {
        self.recorder.stop();
        if let Some(request) = self.request.take() {
            info!(?outcome, "shortcut recording ended");
            request.answer(outcome);
        }
    }
}

impl WaylandFrontend {
    pub(in super::super) fn start_shortcut_recording(&mut self, request: PendingShortcutRecording) {
        let recording = &mut self.shortcut_recording;
        if recording.focused_process != Some(request.process()) {
            request.answer(ShortcutRecordingOutcome::NotFocused);
            return;
        }
        recording.finish(ShortcutRecordingOutcome::Cancelled);
        recording.request = Some(request);
        recording.recorder.listen();
        info!("recording a shortcut");
    }

    pub(super) fn shortcut_recording_focus_changed(&mut self, process: Option<libc::pid_t>) {
        let recording = &mut self.shortcut_recording;
        recording.focused_process = process;
        if recording
            .request
            .as_ref()
            .is_some_and(|request| Some(request.process()) != process)
        {
            recording.finish(ShortcutRecordingOutcome::Cancelled);
        }
    }
}
