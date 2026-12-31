//! Night light: a warmer white at night. `display.nightLight` in the
//! settings document says whether it is on, when it shows and how warm it
//! gets; this module turns that and the time of day into a [`NightStage`],
//! which the gamma controller puts in each display's gamma LUT (in its `CTM`
//! where it has no LUT), before the display's ICC calibration.
//!
//! While a Wayland client (wlsunset, gammastep) sets a gamma ramp, Denial
//! adds no tint of its own: the switch then shows or hides the client's ramp,
//! so it stays the one on and off for the whole desktop.
//!
//! The schedule is a function of the wall clock alone, so a restart or a
//! resume lands where it should without any saved state.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value;
use tracing::{info, warn};

/// Warmth 0 is 6500 K, warmth 1 is 2000 K, evenly in mireds between.
const NEUTRAL_KELVIN: f64 = 6500.0;
const WARMEST_KELVIN: f64 = 2000.0;
const DEFAULT_WARMTH: f64 = 0.4;
const DEFAULT_FROM: u16 = 21 * 60;
const DEFAULT_TO: u16 = 7 * 60;

/// The switch fades in and out over this.
const SWITCH_FADE: Duration = Duration::from_secs(2);
/// A step of the switch's fade: every step writes the LUT, which can wait
/// for the display.
const SWITCH_STEP: Duration = Duration::from_millis(33);
/// A schedule fades in after it starts, and out before it ends, over this.
const SCHEDULE_FADE_MINUTES: f64 = 30.0;
/// How often a schedule looks at the clock, outside a fade and inside one.
const SCHEDULE_CHECK: Duration = Duration::from_secs(60);
const SCHEDULE_FADE_CHECK: Duration = Duration::from_secs(10);
const MINUTES_PER_DAY: f64 = 1440.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Schedule {
    /// Shown whenever the switch is on.
    Always,
    /// From one time of day to another, in minutes after midnight.
    Times { from: u16, to: u16 },
    /// From sunset to sunrise where the timezone is; between `from` and `to`
    /// where that is unknown.
    Sun { from: u16, to: u16 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct NightLightSettings {
    pub(super) enabled: bool,
    pub(super) schedule: Schedule,
    /// 0 to 1.
    pub(super) warmth: f64,
}

impl Default for NightLightSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            schedule: Schedule::Always,
            warmth: DEFAULT_WARMTH,
        }
    }
}

impl NightLightSettings {
    /// From `display.nightLight`: `enabled`, `schedule` (`always`, `times`,
    /// `sun`), `from` and `to` (`HH:MM`), `warmth` (0 to 1). What is missing
    /// or wrong keeps its default.
    pub(super) fn from_document(section: Option<&Value>) -> Self {
        let defaults = Self::default();
        let Some(section) = section.and_then(Value::as_object) else {
            return defaults;
        };
        let time = |key: &str, default: u16| {
            section
                .get(key)
                .and_then(Value::as_str)
                .and_then(parse_time)
                .unwrap_or(default)
        };
        let (from, to) = (time("from", DEFAULT_FROM), time("to", DEFAULT_TO));
        let schedule = match section.get("schedule").and_then(Value::as_str) {
            Some("times") => Schedule::Times { from, to },
            Some("sun") => Schedule::Sun { from, to },
            _ => Schedule::Always,
        };
        Self {
            enabled: section
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(defaults.enabled),
            schedule,
            warmth: section
                .get("warmth")
                .and_then(Value::as_f64)
                .filter(|warmth| warmth.is_finite())
                .map_or(defaults.warmth, |warmth| warmth.clamp(0.0, 1.0)),
        }
    }
}

/// `HH:MM`, as minutes after midnight.
fn parse_time(text: &str) -> Option<u16> {
    let (hours, minutes) = text.trim().split_once(':')?;
    let (hours, minutes) = (hours.parse::<u16>().ok()?, minutes.parse::<u16>().ok()?);
    (hours < 24 && minutes < 60).then_some(hours * 60 + minutes)
}

/// What the displays show of night light now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct NightStage {
    /// How far it is on, 0 to 1. A client's gamma ramp shows this far.
    pub(super) strength: f64,
    /// Denial's own tint: the multiplier for red, green and blue on the
    /// encoded values (gamma 2.2), the strength already in them.
    pub(super) gains: [f64; 3],
}

impl NightStage {
    pub(super) const OFF: Self = Self {
        strength: 0.0,
        gains: [1.0; 3],
    };

    pub(super) fn new(strength: f64, warmth: f64) -> Self {
        let strength = strength.clamp(0.0, 1.0);
        if strength <= 0.0 {
            return Self::OFF;
        }
        let neutral = 1e6 / NEUTRAL_KELVIN;
        let warmest = 1e6 / WARMEST_KELVIN;
        let mired = neutral + (warmest - neutral) * warmth.clamp(0.0, 1.0) * strength;
        Self {
            strength,
            gains: encoded_gains(1e6 / mired),
        }
    }

    /// The stage that turns blue down to `gain`: blue falls all the way from
    /// neutral to the warmest, so one warmth fits.
    pub(super) fn with_blue(gain: f64) -> Self {
        let (mut cooler, mut warmer) = (0.0, 1.0);
        for _ in 0..32 {
            let middle = (cooler + warmer) / 2.0;
            if Self::new(1.0, middle).gains[2] > gain {
                cooler = middle;
            } else {
                warmer = middle;
            }
        }
        Self::new(1.0, cooler)
    }

    /// The same stage without Denial's own tint: for a display where it
    /// would be wrong (HDR), where a client's ramp still follows the switch.
    pub(super) fn untinted(self) -> Self {
        Self {
            strength: self.strength,
            gains: [1.0; 3],
        }
    }

    pub(super) fn tints(&self) -> bool {
        self.gains != [1.0; 3]
    }
}

impl Default for NightStage {
    fn default() -> Self {
        Self::OFF
    }
}

/// Where a black body at `kelvin` lies on the CIE 1931 diagram: Kim et al.'s
/// cubic fit of the Planckian locus, good from 1667 K to 25000 K.
fn planckian_xy(kelvin: f64) -> (f64, f64) {
    let t = kelvin.clamp(1667.0, 25_000.0);
    let (t2, t3) = (t * t, t * t * t);
    let x = if t <= 4000.0 {
        -0.266_123_9e9 / t3 - 0.234_358_9e6 / t2 + 0.877_695_6e3 / t + 0.179_910
    } else {
        -3.025_846_9e9 / t3 + 2.107_037_9e6 / t2 + 0.222_634_7e3 / t + 0.240_390
    };
    let (x2, x3) = (x * x, x * x * x);
    let y = if t <= 2222.0 {
        -1.106_381_4 * x3 - 1.348_110_20 * x2 + 2.185_558_32 * x - 0.202_196_83
    } else if t <= 4000.0 {
        -0.954_947_6 * x3 - 1.374_185_93 * x2 + 2.091_370_15 * x - 0.167_488_67
    } else {
        3.081_758_0 * x3 - 5.873_386_70 * x2 + 3.751_129_97 * x - 0.370_014_83
    };
    (x, y)
}

/// A black body's white in linear sRGB, at a luminance of one.
fn planckian_rgb(kelvin: f64) -> [f64; 3] {
    let (x, y) = planckian_xy(kelvin);
    let (big_x, big_y, big_z) = (x / y, 1.0, (1.0 - x - y) / y);
    [
        3.240_454_2 * big_x - 1.537_138_5 * big_y - 0.498_531_4 * big_z,
        -0.969_266_0 * big_x + 1.876_010_8 * big_y + 0.041_556_0 * big_z,
        0.055_643_4 * big_x - 0.204_025_9 * big_y + 1.057_225_2 * big_z,
    ]
}

/// The channel multipliers that turn the neutral white into a black body's
/// at `kelvin`, on gamma 2.2 encoded values: the brightest channel stays at
/// one, and the neutral temperature is exactly no change.
fn encoded_gains(kelvin: f64) -> [f64; 3] {
    if kelvin >= NEUTRAL_KELVIN {
        return [1.0; 3];
    }
    let (warm, neutral) = (planckian_rgb(kelvin), planckian_rgb(NEUTRAL_KELVIN));
    let relative = [0, 1, 2].map(|channel| (warm[channel] / neutral[channel]).max(0.0));
    let peak = relative.iter().copied().fold(0.0_f64, f64::max);
    if peak <= 0.0 {
        return [1.0; 3];
    }
    relative.map(|value| (value / peak).clamp(0.0, 1.0).powf(1.0 / 2.2))
}

unsafe extern "C" {
    /// POSIX; the libc crate this build locks does not declare it.
    fn tzset();
}

/// The local clock, as the schedule reads it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct LocalTime {
    /// Minutes after local midnight.
    minute: f64,
    /// 0 for the first of January.
    day_of_year: u32,
    /// Local time minus UTC.
    utc_offset_minutes: f64,
}

impl LocalTime {
    fn now() -> Option<Self> {
        // SAFETY: tzset only rereads the system timezone (it follows an
        // /etc/localtime that changed); localtime_r writes into our own tm.
        unsafe {
            tzset();
            let now = libc::time(std::ptr::null_mut());
            let mut tm = std::mem::zeroed::<libc::tm>();
            if libc::localtime_r(&now, &mut tm).is_null() {
                return None;
            }
            Some(Self {
                minute: f64::from(tm.tm_hour * 60 + tm.tm_min) + f64::from(tm.tm_sec) / 60.0,
                day_of_year: u32::try_from(tm.tm_yday).unwrap_or(0),
                utc_offset_minutes: tm.tm_gmtoff as f64 / 60.0,
            })
        }
    }
}

/// Where the timezone is, in degrees: north and east are positive.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    latitude: f64,
    longitude: f64,
}

/// The local sunrise and sunset in minutes after midnight, by NOAA's
/// approximation. `Err(true)` when the sun stays down all day, `Err(false)`
/// when it stays up.
fn sun_times(place: Place, time: LocalTime) -> Result<(f64, f64), bool> {
    use std::f64::consts::TAU;
    let gamma = TAU / 365.0 * (f64::from(time.day_of_year) + (time.minute / 60.0 - 12.0) / 24.0);
    let equation_of_time = 229.18
        * (0.000_075 + 0.001_868 * gamma.cos()
            - 0.032_077 * gamma.sin()
            - 0.014_615 * (2.0 * gamma).cos()
            - 0.040_849 * (2.0 * gamma).sin());
    let declination = 0.006_918 - 0.399_912 * gamma.cos() + 0.070_257 * gamma.sin()
        - 0.006_758 * (2.0 * gamma).cos()
        + 0.000_907 * (2.0 * gamma).sin()
        - 0.002_697 * (3.0 * gamma).cos()
        + 0.001_48 * (3.0 * gamma).sin();
    let latitude = place.latitude.to_radians();
    // The sun's centre 0.833° below the horizon: refraction and its radius.
    let cos_hour_angle = 90.833_f64.to_radians().cos() / (latitude.cos() * declination.cos())
        - latitude.tan() * declination.tan();
    if cos_hour_angle > 1.0 {
        return Err(true);
    }
    if cos_hour_angle < -1.0 {
        return Err(false);
    }
    let hour_angle = cos_hour_angle.acos().to_degrees();
    let noon = 720.0 - 4.0 * place.longitude - equation_of_time + time.utc_offset_minutes;
    let wrap = |minute: f64| minute.rem_euclid(MINUTES_PER_DAY);
    Ok((wrap(noon - 4.0 * hour_angle), wrap(noon + 4.0 * hour_angle)))
}

/// How far a window from `start` to `end` (minutes after midnight, across
/// midnight when `end` is earlier) is on at `minute`: it fades in after
/// `start` and out before `end`. The second value says whether `minute` is
/// in one of those fades.
fn window_strength(start: f64, end: f64, minute: f64) -> (f64, bool) {
    let length = (end - start).rem_euclid(MINUTES_PER_DAY);
    if length <= 0.0 {
        return (0.0, false);
    }
    let into = (minute - start).rem_euclid(MINUTES_PER_DAY);
    if into >= length {
        return (0.0, false);
    }
    let fade = SCHEDULE_FADE_MINUTES.min(length / 2.0);
    let strength = (into / fade).min((length - into) / fade).min(1.0);
    (strength, strength < 1.0)
}

/// The timezone's place from tzdata's tables, by the zone /etc/localtime
/// names.
fn timezone_place() -> Option<(String, Option<Place>)> {
    let target = std::fs::read_link("/etc/localtime").ok()?;
    let target = target.to_string_lossy();
    let (_, zone) = target.split_once("zoneinfo/")?;
    let zone = zone.trim_start_matches("posix/").to_owned();
    let place = ["zone1970.tab", "zone.tab"].iter().find_map(|table| {
        let text = std::fs::read_to_string(Path::new("/usr/share/zoneinfo").join(table)).ok()?;
        text.lines()
            .filter(|line| !line.starts_with('#'))
            .find_map(|line| {
                let mut fields = line.split('\t');
                let (_, coordinates, name) = (fields.next()?, fields.next()?, fields.next()?);
                (name == zone).then(|| parse_iso6709(coordinates)).flatten()
            })
    });
    Some((zone, place))
}

/// tzdata's `±DDMM±DDDMM` or `±DDMMSS±DDDMMSS`.
fn parse_iso6709(text: &str) -> Option<Place> {
    let split = text[1..].find(['+', '-'])? + 1;
    let (latitude, longitude) = text.split_at(split);
    let degrees = |part: &str, degree_digits: usize| -> Option<f64> {
        let (sign, digits) = part.split_at(1);
        let sign = match sign {
            "+" => 1.0,
            "-" => -1.0,
            _ => return None,
        };
        if !digits.bytes().all(|byte| byte.is_ascii_digit())
            || (digits.len() != degree_digits + 2 && digits.len() != degree_digits + 4)
        {
            return None;
        }
        let number = |range: std::ops::Range<usize>| digits.get(range)?.parse::<f64>().ok();
        let whole = number(0..degree_digits)?;
        let minutes = number(degree_digits..degree_digits + 2)?;
        let seconds = if digits.len() == degree_digits + 4 {
            number(degree_digits + 2..degree_digits + 4)?
        } else {
            0.0
        };
        Some(sign * (whole + minutes / 60.0 + seconds / 3600.0))
    };
    Some(Place {
        latitude: degrees(latitude, 2)?,
        longitude: degrees(longitude, 3)?,
    })
}

#[derive(Clone, Copy, Debug)]
struct Fade {
    from: f64,
    start: Instant,
}

/// Night light's state in the compositor loop.
#[derive(Debug, Default)]
pub(super) struct NightLight {
    /// The settings revision `settings` was read from.
    revision: Option<u64>,
    settings: NightLightSettings,
    /// The timezone last looked up, and its place.
    zone: Option<(String, Option<Place>)>,
    /// Timezones already reported as having no place.
    zones_failed: BTreeSet<String>,
    /// What the schedule wants now.
    scheduled: f64,
    fade: Option<Fade>,
    next_check: Option<Instant>,
    powered: bool,
    stage: NightStage,
}

impl NightLight {
    /// Reads the settings when they changed and the clock when it is time,
    /// and gives the stage to show when it changed. `powered`: whether any
    /// display is on; one coming on looks at the clock again, since a
    /// suspend stops the loop's own clock.
    pub(super) fn service(
        &mut self,
        revision: u64,
        settings: impl FnOnce() -> NightLightSettings,
        powered: bool,
        now: Instant,
    ) -> Option<NightStage> {
        let mut check = self.next_check.is_some_and(|due| now >= due);
        let mut switched = false;
        if self.revision != Some(revision) {
            let first = self.revision.is_none();
            self.revision = Some(revision);
            let wanted = settings();
            if wanted != self.settings || first {
                if wanted.enabled != self.settings.enabled
                    || wanted.schedule != self.settings.schedule
                {
                    info!(?wanted, "night light");
                }
                self.settings = wanted;
                check = true;
                // The first reading is the state Denial starts in: no fade.
                switched = !first;
            }
        }
        if powered && !self.powered {
            check = true;
        }
        self.powered = powered;
        if check {
            let (target, next) = self.evaluate();
            if switched && (target - self.shown(now)).abs() > 0.01 {
                self.fade = Some(Fade {
                    from: self.shown(now),
                    start: now,
                });
            }
            self.scheduled = target;
            self.next_check = next.map(|delay| now + delay);
        }
        let stage = NightStage::new(self.shown(now), self.settings.warmth);
        if self
            .fade
            .is_some_and(|fade| now.saturating_duration_since(fade.start) >= SWITCH_FADE)
        {
            self.fade = None;
        }
        (stage != self.stage).then(|| {
            self.stage = stage;
            stage
        })
    }

    /// When the loop should wake for night light next.
    pub(super) fn deadline(&self, now: Instant) -> Option<Instant> {
        let fade = self.fade.map(|_| now + SWITCH_STEP);
        match (fade, self.next_check) {
            (Some(fade), Some(check)) => Some(fade.min(check)),
            (fade, check) => fade.or(check),
        }
    }

    fn shown(&self, now: Instant) -> f64 {
        let Some(fade) = self.fade else {
            return self.scheduled;
        };
        let progress = (now.saturating_duration_since(fade.start).as_secs_f64()
            / SWITCH_FADE.as_secs_f64())
        .clamp(0.0, 1.0);
        let eased = progress * progress * (3.0 - 2.0 * progress);
        fade.from + (self.scheduled - fade.from) * eased
    }

    /// The strength the schedule wants now, and when to look again.
    fn evaluate(&mut self) -> (f64, Option<Duration>) {
        if !self.settings.enabled {
            return (0.0, None);
        }
        let (from, to, sun) = match self.settings.schedule {
            Schedule::Always => return (1.0, None),
            Schedule::Times { from, to } => (from, to, false),
            Schedule::Sun { from, to } => (from, to, true),
        };
        let Some(time) = LocalTime::now() else {
            warn!("night light cannot read the local time; it stays as it is");
            return (self.scheduled, Some(SCHEDULE_CHECK));
        };
        let window = if sun {
            match self.place().map(|place| sun_times(place, time)) {
                Some(Ok((sunrise, sunset))) => (sunset, sunrise),
                // Polar night: on all day. Polar day: off all day.
                Some(Err(dark)) => return (f64::from(u8::from(dark)), Some(SCHEDULE_CHECK)),
                None => (f64::from(from), f64::from(to)),
            }
        } else {
            (f64::from(from), f64::from(to))
        };
        let (strength, fading) = window_strength(window.0, window.1, time.minute);
        let next = if fading {
            SCHEDULE_FADE_CHECK
        } else {
            SCHEDULE_CHECK
        };
        (strength, Some(next))
    }

    /// The timezone's place, looked up again when the timezone changed.
    fn place(&mut self) -> Option<Place> {
        let link = std::fs::read_link("/etc/localtime")
            .ok()
            .map(|target| target.to_string_lossy().into_owned());
        let current = link
            .as_deref()
            .and_then(|target| target.split_once("zoneinfo/"))
            .map(|(_, zone)| zone.trim_start_matches("posix/").to_owned());
        if self.zone.as_ref().map(|(zone, _)| zone) != current.as_ref() {
            self.zone = timezone_place();
            if let Some((zone, place)) = &self.zone {
                match place {
                    Some(place) => info!(
                        zone,
                        ?place,
                        "night light follows the sun where the timezone is"
                    ),
                    None if self.zones_failed.insert(zone.clone()) => {
                        warn!(
                            zone,
                            "tzdata has no place for this timezone; night light keeps its times"
                        );
                    }
                    None => {}
                }
            }
        }
        self.zone.as_ref().and_then(|(_, place)| *place)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_the_document_and_keeps_defaults_for_the_rest() {
        assert_eq!(
            NightLightSettings::from_document(None),
            NightLightSettings::default()
        );
        let settings = NightLightSettings::from_document(Some(&json!({
            "enabled": true,
            "schedule": "times",
            "from": "22:30",
            "to": "6:05",
            "warmth": 3.0,
        })));
        assert!(settings.enabled);
        assert_eq!(
            settings.schedule,
            Schedule::Times {
                from: 22 * 60 + 30,
                to: 6 * 60 + 5
            }
        );
        assert_eq!(settings.warmth, 1.0);
        let wrong = NightLightSettings::from_document(Some(&json!({
            "schedule": "sun",
            "from": "25:00",
            "warmth": "warm",
        })));
        assert_eq!(
            wrong.schedule,
            Schedule::Sun {
                from: DEFAULT_FROM,
                to: DEFAULT_TO
            }
        );
        assert_eq!(wrong.warmth, DEFAULT_WARMTH);
    }

    #[test]
    fn neutral_is_no_change_and_warmer_takes_blue_away() {
        assert_eq!(NightStage::new(0.0, 1.0), NightStage::OFF);
        assert_eq!(NightStage::new(1.0, 0.0).gains, [1.0; 3]);
        let warm = NightStage::new(1.0, 0.4).gains;
        assert_eq!(warm[0], 1.0);
        assert!(warm[1] < 1.0 && warm[2] < warm[1], "{warm:?}");
        let warmest = NightStage::new(1.0, 1.0).gains;
        assert!(warmest[2] < warm[2] && warmest[2] > 0.0, "{warmest:?}");
        let half = NightStage::new(0.5, 1.0).gains;
        assert!(half[2] > warmest[2] && half[2] < 1.0);
    }

    #[test]
    fn a_window_fades_in_after_its_start_and_out_before_its_end() {
        let (from, to) = (21.0 * 60.0, 7.0 * 60.0);
        assert_eq!(window_strength(from, to, 20.0 * 60.0), (0.0, false));
        assert_eq!(window_strength(from, to, from + 15.0), (0.5, true));
        assert_eq!(window_strength(from, to, 2.0 * 60.0), (1.0, false));
        assert_eq!(window_strength(from, to, to - 15.0), (0.5, true));
        assert_eq!(window_strength(from, to, to), (0.0, false));
        assert_eq!(window_strength(from, from, from), (0.0, false));
        // A short window fades over half its length each way.
        assert_eq!(window_strength(600.0, 620.0, 610.0), (1.0, false));
    }

    #[test]
    fn reads_tzdata_coordinates() {
        let rome = parse_iso6709("+4154+01229").expect("Rome");
        assert!((rome.latitude - 41.9).abs() < 1e-9 && (rome.longitude - 12.483_333).abs() < 1e-5);
        let darwin = parse_iso6709("-122824+1305041").expect("Darwin");
        assert!(darwin.latitude < -12.0 && darwin.longitude > 130.0);
        assert_eq!(parse_iso6709("+41x4+01229"), None);
    }

    #[test]
    fn rome_has_its_sunset_at_the_solstices() {
        let rome = Place {
            latitude: 41.9,
            longitude: 12.4833,
        };
        let at = |day_of_year, utc_offset_minutes| LocalTime {
            minute: 12.0 * 60.0,
            day_of_year,
            utc_offset_minutes,
        };
        // Published times: 21 December 07:33 and 16:42 (UTC+1), 21 June
        // 05:36 and 20:48 (UTC+2).
        let (sunrise, sunset) = sun_times(rome, at(354, 60.0)).expect("winter");
        assert!((sunrise - (7.0 * 60.0 + 33.0)).abs() < 4.0, "{sunrise}");
        assert!((sunset - (16.0 * 60.0 + 42.0)).abs() < 4.0, "{sunset}");
        let (sunrise, sunset) = sun_times(rome, at(171, 120.0)).expect("summer");
        assert!((sunrise - (5.0 * 60.0 + 36.0)).abs() < 4.0, "{sunrise}");
        assert!((sunset - (20.0 * 60.0 + 48.0)).abs() < 4.0, "{sunset}");
        let tromso = Place {
            latitude: 69.65,
            longitude: 18.96,
        };
        assert_eq!(sun_times(tromso, at(354, 60.0)), Err(true));
        assert_eq!(sun_times(tromso, at(171, 120.0)), Err(false));
    }

    #[test]
    fn the_switch_fades_and_the_first_reading_does_not() {
        let start = Instant::now();
        let on = || NightLightSettings {
            enabled: true,
            ..NightLightSettings::default()
        };
        let mut night = NightLight::default();
        let stage = night.service(1, on, true, start).expect("on at start");
        assert_eq!(stage.strength, 1.0, "no fade at start");
        assert_eq!(night.deadline(start), None);

        let off = NightLightSettings::default;
        assert_eq!(
            night.service(2, off, true, start),
            None,
            "the fade starts at full"
        );
        let middle = night
            .service(2, off, true, start + SWITCH_FADE / 2)
            .expect("fading");
        assert!((middle.strength - 0.5).abs() < 1e-9);
        assert!(night.deadline(start + SWITCH_FADE / 2).is_some());
        let end = night
            .service(2, off, true, start + SWITCH_FADE)
            .expect("faded out");
        assert_eq!(end, NightStage::OFF);
        assert_eq!(night.deadline(start + SWITCH_FADE), None);
    }
}
