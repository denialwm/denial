//! How tall the mobile shell's status bar is.
//!
//! Its clock and marks need 48 logical pixels. Where the front camera reaches
//! below that, whoever builds the system for the phone says how far down the
//! bar goes, in the panel's pixels (docs/hardware/STATUS_BAR.md). The shell
//! reads the same file and works out the same height from the size of its
//! screen, so it has it in the frame that turns or rescales it:
//! `status_bar_height.dart` in denial_desktop. Keep the two alike.

use std::fs;
use std::io::ErrorKind;
use std::sync::LazyLock;

use denial_core::topology::{OutputSpec, SCALE_BASE};
use serde::Deserialize;
use tracing::warn;

use super::output_policy::is_internal_panel;

const PATH: &str = "/etc/denial/status-bar.json";

/// Without the file, on a phone on its side and on a monitor.
pub(super) const USUAL_HEIGHT: i32 = 48;

#[derive(Debug, Deserialize)]
struct StatusBar {
    /// The panel's shorter side.
    panel_width: u32,
    height: u32,
}

impl StatusBar {
    fn parse(text: &[u8]) -> Result<Self, String> {
        let bar: Self = serde_json::from_slice(text).map_err(|error| error.to_string())?;
        if bar.height == 0 || bar.height > bar.panel_width / 4 {
            return Err(format!(
                "a height of {} does not fit a panel {} wide",
                bar.height, bar.panel_width
            ));
        }
        Ok(bar)
    }

    /// In whole logical pixels, as windows are: up, so the bar still covers
    /// what it was made taller for.
    fn height_on(&self, output: &OutputSpec) -> i32 {
        let screen = output.transformed_pixel_size();
        if !is_internal_panel(&output.name) || screen.width > screen.height {
            return USUAL_HEIGHT;
        }
        let height = u64::from(self.height) * u64::from(screen.width) * u64::from(SCALE_BASE);
        let height = height.div_ceil(u64::from(self.panel_width) * u64::from(output.scale_120));
        i32::try_from(height)
            .unwrap_or(USUAL_HEIGHT)
            .max(USUAL_HEIGHT)
    }
}

/// The status bar's height on `output`, in its logical pixels. The file is
/// read once.
pub(super) fn height_on(output: &OutputSpec) -> i32 {
    static BAR: LazyLock<Option<StatusBar>> = LazyLock::new(|| {
        match fs::read(PATH) {
            Err(error) if error.kind() == ErrorKind::NotFound => return None,
            text => text.map_err(|error| error.to_string()),
        }
        .and_then(|text| StatusBar::parse(&text))
        .inspect_err(|error| warn!(path = PATH, error, "the status bar keeps its usual height"))
        .ok()
    });
    BAR.as_ref()
        .map_or(USUAL_HEIGHT, |bar| bar.height_on(output))
}

#[cfg(test)]
mod tests {
    use denial_core::topology::{LogicalPoint, OutputId, OutputTransform, PixelSize};

    use super::*;

    fn output(name: &str, mode: (u32, u32), scale_120: u32) -> OutputSpec {
        OutputSpec {
            id: OutputId(1),
            name: name.into(),
            position: LogicalPoint::new(0, 0),
            mode: PixelSize::new(mode.0, mode.1),
            scale_120,
            refresh_millihz: 90_000,
            transform: OutputTransform::Normal,
        }
    }

    /// The shell's `status_bar_height_test.dart` has the same numbers.
    #[test]
    fn a_height_in_panel_pixels_holds_at_every_scale() {
        let bar = StatusBar::parse(br#"{"panel_width": 1080, "height": 120}"#).unwrap();
        for (scale_120, height) in [
            (120, 120),
            (210, 69),
            (240, 60),
            (270, 54),
            (288, 50),
            (300, 48),
            // The marks need their room where the camera no longer does.
            (360, 48),
        ] {
            let output = output("DSI-1", (1080, 2340), scale_120);
            assert_eq!(bar.height_on(&output), height, "scale {scale_120}");
        }
        // The same glass at a lower resolution.
        assert_eq!(bar.height_on(&output("DSI-1", (720, 1560), 160)), 60);
    }

    #[test]
    fn a_phone_on_its_side_and_a_monitor_keep_the_usual_height() {
        let bar = StatusBar::parse(br#"{"panel_width": 1080, "height": 120}"#).unwrap();
        let mut phone = output("DSI-1", (1080, 2340), 240);
        for (transform, height) in [
            (OutputTransform::Normal, 60),
            (OutputTransform::Rotate90, 48),
            (OutputTransform::Rotate180, 60),
            (OutputTransform::Rotate270, 48),
        ] {
            phone.transform = transform;
            assert_eq!(bar.height_on(&phone), height, "{transform:?}");
        }
        assert_eq!(bar.height_on(&output("DP-1", (1080, 1920), 120)), 48);
        assert_eq!(bar.height_on(&output("DP-1", (1920, 1080), 120)), 48);
    }

    #[test]
    fn a_height_that_cannot_be_is_refused() {
        for text in [
            "",
            "{}",
            r#"{"height": 120}"#,
            r#"{"panel_width": 1080, "height": 0}"#,
            r#"{"panel_width": 1080, "height": -120}"#,
            r#"{"panel_width": 1080, "height": 120.5}"#,
            r#"{"panel_width": 1080, "height": "120"}"#,
            r#"{"panel_width": 1080, "height": 271}"#,
            r#"{"panel_width": 0, "height": 120}"#,
        ] {
            assert!(StatusBar::parse(text.as_bytes()).is_err(), "{text}");
        }
    }
}
