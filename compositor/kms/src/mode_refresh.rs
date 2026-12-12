//! The refresh a KMS mode really scans out at.
//!
//! Mainline kernels (5.9 and later) export `vrefresh` computed from the pixel
//! clock and the totals, so the two always agree within rounding. Older
//! kernels export the driver's own `vrefresh`, and Qualcomm's downstream
//! `msm_drm` DSI driver fills it with the panel rate while `clock` holds a
//! figure that over the totals gives 36 or 48 Hz for a 90 Hz panel. Where the
//! two disagree by more than rounding, the driver's `vrefresh` is the panel's
//! rate, and the pixel clock is taken as the one that rate implies.

use smithay::output::Mode as OutputMode;
use smithay::reexports::drm::control::{Mode, ModeFlags};

/// Smithay's output mode for `mode`, its refresh taken from the driver's
/// `vrefresh` where the pixel clock cannot be right.
pub fn output_mode(mode: Mode) -> OutputMode {
    let mut output = OutputMode::from(mode);
    if let Some(hz) = driver_refresh_hz(&mode)
        && let Ok(millihertz) = i32::try_from(u64::from(hz) * 1000)
    {
        output.refresh = millihertz;
    }
    output
}

/// The refresh of `mode` in mHz, 0 when the mode does not say.
pub fn refresh_millihz(mode: Mode) -> u32 {
    u32::try_from(output_mode(mode).refresh).unwrap_or(0)
}

/// The pixel clock in kHz that scans `mode`'s totals at its real refresh.
pub fn pixel_clock_khz(mode: &Mode) -> u32 {
    let Some(hz) = driver_refresh_hz(mode) else {
        return mode.clock();
    };
    let pixels = u64::from(mode.hsync().2) * u64::from(mode.vsync().2);
    u32::try_from((pixels * u64::from(hz)).div_ceil(1000)).unwrap_or(mode.clock())
}

fn driver_refresh_hz(mode: &Mode) -> Option<u32> {
    let progressive = !mode
        .flags()
        .intersects(ModeFlags::INTERLACE | ModeFlags::DBLSCAN)
        && mode.vscan() <= 1;
    if !progressive {
        return None;
    }
    driver_refresh(
        mode.clock(),
        mode.hsync().2,
        mode.vsync().2,
        mode.vrefresh(),
    )
}

/// `vrefresh` when it disagrees with the pixel clock over the totals by more
/// than the kernel's rounding to whole hertz.
fn driver_refresh(
    clock_khz: u32,
    horizontal_total: u16,
    vertical_total: u16,
    vrefresh: u32,
) -> Option<u32> {
    let pixels = u64::from(horizontal_total) * u64::from(vertical_total);
    if vrefresh == 0 || pixels == 0 {
        return None;
    }
    let computed = (u64::from(clock_khz) * 1000 + pixels / 2) / pixels;
    (computed.abs_diff(u64::from(vrefresh)) > 1).then_some(vrefresh)
}

#[cfg(test)]
mod tests {
    use super::driver_refresh;

    #[test]
    fn consistent_modes_keep_their_pixel_clock() {
        // 3840x2160 at 59.94 Hz: vrefresh rounds to 60.
        assert_eq!(driver_refresh(593_407, 4400, 2250, 60), None);
        // The 12R's 120 Hz panel.
        assert_eq!(driver_refresh(1_185_840, 3660, 2700, 120), None);
        assert_eq!(driver_refresh(1_185_840, 3660, 2700, 0), None);
        assert_eq!(driver_refresh(1_185_840, 0, 2700, 120), None);
    }

    #[test]
    fn downstream_dsi_modes_take_the_drivers_refresh() {
        // Galaxy Tab A9+: 108993 kHz over these totals is 36.263 Hz.
        assert_eq!(driver_refresh(108_993, 1360, 2210, 90), Some(90));
        assert_eq!(driver_refresh(108_993, 1360, 2210, 60), Some(60));
    }
}
