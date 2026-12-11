//! Seamless refresh switching: an output shows another refresh rate of the
//! user's mode, the same picture with other blanking, without a modeset. The CRTC's `MODE_ID` rides on an ordinary flip, never with
//! `ALLOW_MODESET`; `TEST_ONLY` decides which rates the driver retimes that
//! way, and a rate it refuses is never offered.
//!
//! A fullscreen client names the rate its content is made for
//! (`denial_surface_frame_timeline_v1.set_frame_rate`). The output takes the
//! same rate when it has it, otherwise the highest whole multiple up to the
//! user's rate, otherwise stays at the user's rate. When no fullscreen client
//! asks any more, it goes back to the user's rate.
//!
//! A hold (`refresh.hold` on the control socket, for a built-in panel) wins
//! over both while the output has its exact rate: a stylus that syncs only
//! at one rate gets it for as long as it is in use.
//! The always-on display holds the same way while it shows its picture,
//! with the rate its profile names (`ambient_display`), ahead of a
//! control-socket hold.
//!
//! `DENIAL_REFRESH_FLOOR` (Hz) keeps content from taking a rate below it:
//! 30 Hz content then gets a whole multiple at or above the floor. A hold
//! and the user's own rate are never held to it.

use std::os::fd::AsFd;
use std::sync::OnceLock;

use denial_core::volition::PlaneCommit;
use smithay::backend::drm::{DrmDevice, DrmDeviceFd};
use smithay::output::Mode as OutputMode;
use smithay::reexports::drm::control::{
    Device as ControlDevice, Mode, RawResourceHandle, framebuffer, property,
};
use tracing::{info, warn};

use super::super::kms_state::{Scanout, seamless_refresh_modes};

/// A rate within this share of a multiple of the frame rate counts as it.
const RATE_TOLERANCE: f64 = 0.01;

/// The lowest rate content may take, in mHz (`DENIAL_REFRESH_FLOOR`, Hz).
/// 0 when unset.
fn floor() -> u32 {
    static FLOOR: OnceLock<u32> = OnceLock::new();
    *FLOOR.get_or_init(|| {
        let Some(value) = std::env::var_os("DENIAL_REFRESH_FLOOR") else {
            return 0;
        };
        match value
            .to_str()
            .and_then(|value| value.trim().parse::<u32>().ok())
        {
            Some(hz) if hz <= 1_000 => hz * 1_000,
            _ => {
                warn!(
                    ?value,
                    "refresh: DENIAL_REFRESH_FLOOR is not a rate in Hz; ignored"
                );
                0
            }
        }
    })
}

pub(super) struct RefreshSwitch {
    /// Frees the mode blobs when the switch goes.
    drm: DrmDeviceFd,
    crtc: RawResourceHandle,
    mode_id: property::Handle,
    /// The user's mode first, then the rates `TEST_ONLY` accepted, each with
    /// its mode blob.
    modes: Vec<(Mode, u64)>,
    /// Cached rates in mHz matching `modes` (user's first).
    rates_mhz: Vec<u32>,
    /// Last `(frame_rate, hold)` passed to `request()`.
    last_request: Option<(Option<u32>, Option<u32>)>,
    /// What KMS shows (`modes` index).
    shown: usize,
    /// What the policy asks for.
    wanted: usize,
    /// What the commit in flight switches to.
    in_flight: Option<usize>,
}

impl RefreshSwitch {
    /// The rates `scanout` can switch to from what it shows, `framebuffer`
    /// on its primary plane through `request`. None when there are none.
    pub(super) fn discover(
        drm: &DrmDevice,
        scanout: &Scanout,
        request: &PlaneCommit,
        framebuffer: framebuffer::Handle,
    ) -> Option<Self> {
        let user = scanout.output.mode;
        let connector = drm.get_connector(scanout.output.connector, false).ok()?;
        let candidates = seamless_refresh_modes(user, connector.modes());
        if candidates.is_empty() {
            return None;
        }
        let crtc: RawResourceHandle = scanout.output.crtc.into();
        let mode_id = crtc_property(drm, scanout, "MODE_ID")?;
        let shown = scanout.shown_mode();
        let mut modes = Vec::with_capacity(candidates.len() + 1);
        let mut refused = Vec::new();
        for mode in std::iter::once(user).chain(candidates) {
            let Some(blob) = mode_blob(drm, mode) else {
                continue;
            };
            // The mode on screen needs no test, and the user's is where
            // Smithay's next commit goes anyway.
            let accepted = mode == shown
                || mode == user
                || request
                    .with_mode(crtc, mode_id, blob)
                    .test(drm.as_fd(), framebuffer)
                    .is_ok();
            if accepted {
                modes.push((mode, blob));
            } else {
                refused.push(mode.vrefresh());
                let _ = drm.destroy_property_blob(blob);
            }
        }
        if !refused.is_empty() {
            warn!(
                output = scanout.output.name,
                ?refused,
                "refresh: the display refused switching to these rates without a modeset"
            );
        }
        if modes.len() < 2 {
            for (_, blob) in modes {
                let _ = drm.destroy_property_blob(blob);
            }
            return None;
        }
        let shown = modes
            .iter()
            .position(|(mode, _)| *mode == shown)
            .unwrap_or(0);
        info!(
            output = scanout.output.name,
            rates = ?modes.iter().map(|(mode, _)| mode.vrefresh()).collect::<Vec<_>>(),
            shown = modes[shown].0.vrefresh(),
            floor_hz = floor() / 1_000,
            "refresh: rates the output switches between without a modeset"
        );
        let rates_mhz = modes.iter().map(|(mode, _)| millihertz(*mode)).collect();
        Some(Self {
            drm: drm.device_fd().clone(),
            crtc,
            mode_id,
            modes,
            rates_mhz,
            last_request: None,
            shown,
            wanted: shown,
            in_flight: None,
        })
    }

    /// Every rate, in mHz, the user's first.
    pub(super) fn rates(&self) -> Vec<u32> {
        self.rates_mhz.clone()
    }

    /// Asks for `hold` mHz when the output has that rate, else for the rate
    /// that suits content made at `frame_rate` mHz, else the user's rate.
    /// Whether that changes what the output wants.
    pub(super) fn request(&mut self, frame_rate: Option<u32>, hold: Option<u32>) -> bool {
        let key = (frame_rate, hold);
        if self.last_request == Some(key) {
            return false;
        }
        self.last_request = Some(key);
        let wanted = pick(&self.rates_mhz, frame_rate, hold, floor());
        let changed = wanted != self.wanted;
        self.wanted = wanted;
        changed
    }

    /// Whether a seamless refresh change is queued or currently in flight.
    pub(super) fn pending(&self) -> bool {
        self.wanted != self.shown || self.in_flight.is_some()
    }

    /// The request for the next flip: `request` with the switch, when one
    /// is due and none is in flight.
    pub(super) fn apply(&self, request: &PlaneCommit) -> Option<PlaneCommit> {
        (self.in_flight.is_none() && self.wanted != self.shown)
            .then(|| request.with_mode(self.crtc, self.mode_id, self.modes[self.wanted].1))
    }

    /// The flip carrying `apply`'s switch was queued.
    pub(super) fn queued(&mut self) {
        self.in_flight = Some(self.wanted);
    }

    /// The commit in flight did not reach the screen.
    pub(super) fn dropped(&mut self) {
        self.in_flight = None;
    }

    /// A flip completed. The mode it switched to, if it carried a switch.
    pub(super) fn presented(&mut self) -> Option<Mode> {
        let index = self.in_flight.take()?;
        self.shown = index;
        Some(self.modes[index].0)
    }

    /// Smithay committed the user's mode (a wake, a rebuild): KMS shows it.
    /// The user's mode, if that changed what the output shows.
    pub(super) fn reset(&mut self) -> Option<Mode> {
        self.in_flight = None;
        let changed = self.shown != 0;
        self.shown = 0;
        changed.then_some(self.modes[0].0)
    }
}

impl Drop for RefreshSwitch {
    fn drop(&mut self) {
        for (_, blob) in &self.modes {
            let _ = self.drm.destroy_property_blob(*blob);
        }
    }
}

fn crtc_property(drm: &DrmDevice, scanout: &Scanout, name: &str) -> Option<property::Handle> {
    let properties = drm.get_properties(scanout.output.crtc).ok()?;
    let (handles, _) = properties.as_props_and_values();
    handles.iter().copied().find(|handle| {
        drm.get_property(*handle)
            .is_ok_and(|info| info.name().to_bytes() == name.as_bytes())
    })
}

fn mode_blob(drm: &DrmDevice, mode: Mode) -> Option<u64> {
    match drm.create_property_blob(&mode).ok()? {
        property::Value::Blob(blob) => Some(blob),
        _ => None,
    }
}

pub(in super::super) fn millihertz(mode: Mode) -> u32 {
    u32::try_from(OutputMode::from(mode).refresh).unwrap_or(0)
}

/// Which whole multiple of `frame_rate` mHz `rate` mHz is, if any.
fn multiple(rate: u32, frame_rate: u32) -> Option<u32> {
    if frame_rate == 0 {
        return None;
    }
    let ratio = f64::from(rate) / f64::from(frame_rate);
    let whole = ratio.round();
    (whole >= 1.0 && (ratio - whole).abs() <= RATE_TOLERANCE * whole).then_some(whole as u32)
}

/// Which of `rates` (mHz, the user's first) to show: `hold`'s own rate,
/// else what suits content at `frame_rate` from `floor` mHz up, else the
/// user's.
fn pick(rates: &[u32], frame_rate: Option<u32>, hold: Option<u32>, floor: u32) -> usize {
    hold.and_then(|rate| rates.iter().position(|&r| multiple(r, rate) == Some(1)))
        .or_else(|| frame_rate.and_then(|rate| choose(rates, rate, floor)))
        .unwrap_or(0)
}

/// Which of `rates` (mHz, the user's first) suits content at `frame_rate`
/// mHz, among those from `floor` mHz up: the same rate, else the highest
/// whole multiple up to the user's rate, else none.
fn choose(rates: &[u32], frame_rate: u32, floor: u32) -> Option<usize> {
    let user = *rates.first()?;
    if frame_rate == 0 {
        return None;
    }
    let allowed = |rate: u32| rate + rate / 100 >= floor;
    if let Some(equal) = rates
        .iter()
        .position(|&rate| allowed(rate) && multiple(rate, frame_rate) == Some(1))
    {
        return Some(equal);
    }
    rates
        .iter()
        .enumerate()
        .filter(|&(_, &rate)| {
            allowed(rate) && rate <= user + user / 100 && multiple(rate, frame_rate).is_some()
        })
        .max_by_key(|&(_, &rate)| rate)
        .map(|(index, _)| index)
}

#[cfg(test)]
mod tests {
    use super::{choose, pick};

    const PANEL: [u32; 4] = [144_000, 120_000, 90_000, 60_000];

    #[test]
    fn content_gets_its_own_rate_then_the_highest_multiple_up_to_the_users() {
        assert_eq!(choose(&PANEL, 60_000, 0), Some(3));
        assert_eq!(choose(&PANEL, 144_000, 0), Some(0));
        assert_eq!(choose(&PANEL, 30_000, 0), Some(1));
        assert_eq!(choose(&PANEL, 45_000, 0), Some(2));
        assert_eq!(choose(&PANEL, 59_940, 0), Some(3));
        assert_eq!(choose(&PANEL, 50_000, 0), None);
        assert_eq!(choose(&PANEL, 0, 0), None);
    }

    #[test]
    fn a_multiple_never_goes_above_the_users_rate() {
        let user_60 = [60_000, 144_000, 120_000, 90_000];
        assert_eq!(choose(&user_60, 30_000, 0), Some(0));
        assert_eq!(choose(&user_60, 120_000, 0), Some(2));
        assert_eq!(choose(&user_60, 40_000, 0), None);
    }

    #[test]
    fn a_hold_wins_only_with_its_own_rate() {
        let pad = [144_253, 120_002, 60_001];
        assert_eq!(pick(&pad, Some(60_000), Some(120_000), 0), 1);
        assert_eq!(pick(&pad, None, Some(120_000), 0), 1);
        assert_eq!(pick(&pad, Some(60_000), Some(90_000), 0), 2);
        assert_eq!(pick(&pad, None, Some(240_000), 0), 0);
        assert_eq!(pick(&pad, None, None, 0), 0);
    }

    #[test]
    fn content_never_takes_a_rate_below_the_floor() {
        // sheng's factory rates, the user at 120 Hz (#390).
        let sheng = [120_000, 144_000, 90_000, 60_000, 50_000, 48_000, 30_000];
        assert_eq!(choose(&sheng, 30_000, 0), Some(6));
        assert_eq!(choose(&sheng, 30_000, 60_000), Some(0));
        assert_eq!(choose(&sheng, 60_000, 60_000), Some(3));
        assert_eq!(choose(&sheng, 59_940, 60_000), Some(3));
        assert_eq!(choose(&sheng, 48_000, 60_000), None);
        let user_60 = [60_000, 120_000, 30_000];
        assert_eq!(choose(&user_60, 30_000, 60_000), Some(0));
        // A hold is not held to the floor.
        assert_eq!(pick(&sheng, Some(60_000), Some(30_000), 60_000), 6);
    }
}
