//! The built-in panel's brightness follows the light around the device, while
//! `display.automaticBrightness` is on. The brightness worker knows how bright
//! a panel should be in which light; here the light sensor runs while the
//! panel is lit, and its readings go there.

use tracing::info;

use super::RuntimeState;
use super::kms_state::Scanout;
use super::output_policy;
use super::system_sensor::{ProxySensor, Reading, SystemSensor};

/// The light around the device in lux, where a sensor reads it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Light(Option<f64>);

impl Reading for Light {
    const SENSOR: &'static str = "light";
    const PRESENT: &'static str = "HasLight";
    const PROPERTY: &'static str = "Light";
    // Some sensors read in their own units, which no lux curve fits.
    const PROXY: ProxySensor = ProxySensor {
        claim: "ClaimLight",
        release: "ReleaseLight",
        present: "HasAmbientLight",
        property: "LightLevel",
        requires: Some(("LightLevelUnit", "lux")),
    };
    const NONE: Self = Self(None);

    type Value = f64;

    fn read(lux: f64) -> Self {
        Self((lux.is_finite() && lux >= 0.0).then_some(lux))
    }

    /// The eye judges light by ratio. A quarter more or less is the least
    /// that moves the panel, so a sensor's noise never does.
    fn differs(self, last: Self) -> bool {
        match (self.0, last.0) {
            (Some(lux), Some(last)) => (lux.ln_1p() - last.ln_1p()).abs() >= 0.22,
            _ => true,
        }
    }
}

#[derive(Default)]
pub(super) struct AutomaticBrightness {
    /// The settings revision `on` was read from.
    revision: Option<u64>,
    on: bool,
    reading: Option<Light>,
}

impl AutomaticBrightness {
    pub(super) fn note(&mut self, light: Light) {
        self.reading = Some(light);
    }
}

pub(super) fn synchronize(sensor: &SystemSensor, scanouts: &[Scanout], events: &mut RuntimeState) {
    let settings = &events.frontend().settings;
    let revision = settings.revision();
    let mut turned_off = false;
    if events.automatic_brightness.revision != Some(revision) {
        let on = settings.automatic_brightness();
        let state = &mut events.automatic_brightness;
        state.revision = Some(revision);
        if state.on != on {
            info!(on, "automatic brightness");
        }
        turned_off = state.on && !on;
        state.on = on;
    }
    let on = events.automatic_brightness.on;
    let reading = events.automatic_brightness.reading.take();
    if !on && !turned_off {
        sensor.set_wanted(false);
        return;
    }
    let panel = scanouts
        .iter()
        .find(|scanout| output_policy::is_internal_panel(&scanout.output.name));
    sensor.set_wanted(
        on && panel.is_some_and(|panel| {
            panel.powered
                && !events.ambient_display.refreshing(panel.output.id)
                && !events.fingerprint.exclusive_for(panel.output.id)
        }),
    );
    let target = if turned_off {
        Some(None)
    } else if let Some(Light(Some(lux))) = reading {
        Some(Some(lux))
    } else {
        None
    };
    let Some(lux) = target else {
        return;
    };
    let Some(((panel, monitor_id), controls)) = panel
        .and_then(|panel| Some((panel, i64::try_from(panel.output.id.0).ok()?)))
        .zip(events.system_controls.as_ref())
    else {
        return;
    };
    controls.follow_light(panel.output.name.clone(), monitor_id, lux);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_moves_nothing_and_a_lamp_does() {
        assert!(!Light::read(105.0).differs(Light::read(100.0)));
        assert!(!Light::read(0.1).differs(Light::read(0.0)));
        assert!(Light::read(200.0).differs(Light::read(100.0)));
        assert!(Light::read(100.0).differs(Light::NONE));
        assert_eq!(Light::read(f64::NAN), Light::NONE);
    }
}
