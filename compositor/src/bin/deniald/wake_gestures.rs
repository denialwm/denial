//! Which input device reports the touch controller's double tap.
//!
//! KEY_WAKEUP wakes the phone from whatever reports it. For the user to turn
//! the double tap off (`power.doubleTapToWake`), Denial has to know which of
//! them it is, and nothing the kernel offers says so. Whoever builds the
//! system for the phone does (docs/hardware/WAKE_GESTURES.md).

use std::fs;
use std::io::ErrorKind;
use std::sync::LazyLock;

use serde::Deserialize;
use tracing::warn;

const PATH: &str = "/etc/denial/wake-gestures.json";

#[derive(Debug, Deserialize)]
struct WakeGestures {
    /// The input device's name.
    double_tap: String,
}

impl WakeGestures {
    fn parse(text: &[u8]) -> Result<Self, String> {
        let gestures: Self = serde_json::from_slice(text).map_err(|error| error.to_string())?;
        if gestures.double_tap.trim().is_empty() {
            return Err("double_tap names no input device".to_owned());
        }
        Ok(gestures)
    }
}

/// Whether KEY_WAKEUP from `device` is the touch controller's double tap. The
/// file is read once.
pub(super) fn is_double_tap(device: &str) -> bool {
    static GESTURES: LazyLock<Option<WakeGestures>> = LazyLock::new(|| {
        match fs::read(PATH) {
            Err(error) if error.kind() == ErrorKind::NotFound => return None,
            text => text.map_err(|error| error.to_string()),
        }
        .and_then(|text| WakeGestures::parse(&text))
        .inspect_err(|error| warn!(path = PATH, error, "a double tap always wakes"))
        .ok()
    });
    GESTURES
        .as_ref()
        .is_some_and(|gestures| gestures.double_tap == device)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_names_one_input_device() {
        let gestures = WakeGestures::parse(br#"{"double_tap": "Goodix Berlin Gesture"}"#).unwrap();
        assert_eq!(gestures.double_tap, "Goodix Berlin Gesture");
        for text in [
            "",
            "{}",
            r#"{"double_tap": true}"#,
            r#"{"double_tap": " "}"#,
        ] {
            assert!(WakeGestures::parse(text.as_bytes()).is_err(), "{text}");
        }
    }
}
