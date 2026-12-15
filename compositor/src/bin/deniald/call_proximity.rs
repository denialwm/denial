//! Keeps the phone's screen dark while it is at the ear during a call.
//!
//! The screen turns off without the lock and without the always-on clock, and
//! lights again when the phone leaves the ear or the call ends. Touches on a
//! dark screen reach nothing, so a cheek cannot press anything.

use std::time::Instant;

use denial_core::topology::OutputId;
use tracing::info;

use super::RuntimeState;
use super::kms_state::Scanout;
use super::output_policy;
use super::system_sensor::{ProxySensor, Reading, SystemSensor};

/// Whether something is close to the screen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Near(pub(super) bool);

impl Reading for Near {
    const SENSOR: &'static str = "proximity";
    const PRESENT: &'static str = "HasProximity";
    const PROPERTY: &'static str = "Near";
    const PROXY: ProxySensor = ProxySensor {
        claim: "ClaimProximity",
        release: "ReleaseProximity",
        present: "HasProximity",
        property: "ProximityNear",
        requires: None,
    };
    const NONE: Self = Self(false);
    // The last call may have ended at the ear.
    const STARTS_WITH_LAST: bool = false;

    type Value = bool;

    fn read(value: bool) -> Self {
        Self(value)
    }
}

#[derive(Default)]
pub(super) struct CallProximity {
    near: bool,
    /// The panel turned off for the ear.
    dark: Option<OutputId>,
}

impl CallProximity {
    pub(super) fn note(&mut self, Near(near): Near) {
        self.near = near;
    }

    pub(super) fn keeps_dark(&self, output: OutputId) -> bool {
        self.dark == Some(output)
    }

    /// The panel's new power state, if it changes: `panel` is the phone's
    /// panel while it is lit.
    fn turn(&mut self, on_call: bool, panel: Option<OutputId>) -> Option<(OutputId, bool)> {
        self.near &= on_call;
        match (self.near, self.dark) {
            (true, None) => {
                self.dark = panel;
                panel.map(|panel| (panel, false))
            }
            (false, Some(panel)) => {
                self.dark = None;
                Some((panel, true))
            }
            _ => None,
        }
    }
}

pub(super) fn synchronize(sensor: &SystemSensor, scanouts: &[Scanout], events: &mut RuntimeState) {
    let on_call = events.phone_call_under_way();
    sensor.set_wanted(on_call);
    let panel = scanouts
        .iter()
        .find(|scanout| scanout.powered && output_policy::is_internal_panel(&scanout.output.name))
        .map(|scanout| scanout.output.id)
        .filter(|output| !events.ambient_display.covers(*output));
    match events.call_proximity.turn(on_call, panel) {
        None => {}
        Some((output, true)) => {
            let request = events.idle_policy.wake_output_now(output, Instant::now());
            events.queue_idle_power_requests([request]);
            info!("lit the screen: the phone left the ear or the call ended");
        }
        Some((output, false)) => {
            events.output_power_requests.insert(output, false);
            info!("turned the screen off: the phone is at the ear");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PANEL: OutputId = OutputId(1);

    #[test]
    fn ear_turns_the_screen_off_once_and_back_on() {
        let mut call = CallProximity::default();
        assert_eq!(call.turn(true, Some(PANEL)), None);
        call.note(Near(true));
        assert_eq!(call.turn(true, Some(PANEL)), Some((PANEL, false)));
        assert!(call.keeps_dark(PANEL));
        assert_eq!(call.turn(true, None), None);
        call.note(Near(false));
        assert_eq!(call.turn(true, None), Some((PANEL, true)));
        assert!(!call.keeps_dark(PANEL));
    }

    #[test]
    fn hanging_up_at_the_ear_lights_the_screen() {
        let mut call = CallProximity::default();
        call.note(Near(true));
        call.turn(true, Some(PANEL));
        assert_eq!(call.turn(false, None), Some((PANEL, true)));
        assert_eq!(call.turn(true, Some(PANEL)), None);
    }

    #[test]
    fn a_dark_screen_stays_as_it_is() {
        let mut call = CallProximity::default();
        call.note(Near(true));
        assert_eq!(call.turn(true, None), None);
        call.note(Near(false));
        assert_eq!(call.turn(true, None), None);
    }
}
