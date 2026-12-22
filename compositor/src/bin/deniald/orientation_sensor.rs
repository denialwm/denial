//! Which way up the device is held, from steinerd or iio-sensor-proxy.

use std::time::{Duration, Instant};

use denial_core::topology::OutputTransform;
use tracing::debug;

use super::system_sensor::{ProxySensor, Reading};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Orientation {
    Undefined,
    Normal,
    BottomUp,
    LeftUp,
    RightUp,
}

impl Orientation {
    pub(super) const fn output_rotation(self) -> OutputTransform {
        match self {
            Self::Undefined | Self::Normal => OutputTransform::Normal,
            Self::BottomUp => OutputTransform::Rotate180,
            // steinerd names the physical edge which points upward.
            // The desktop must turn in the opposite direction to remain
            // upright in panel coordinates.
            Self::LeftUp => OutputTransform::Rotate90,
            Self::RightUp => OutputTransform::Rotate270,
        }
    }

    /// Service loss and unknown readings are not an instruction to return to
    /// natural orientation. Keep the last valid reading for later unlocking.
    pub(super) fn update_rotation(self, latest: &mut OutputTransform) {
        if self != Self::Undefined {
            *latest = self.output_rotation();
        }
    }

    /// Coalescing must not let a service-loss marker erase a valid reading
    /// already queued during the same calloop dispatch.
    pub(super) fn update_pending(self, pending: &mut Option<Self>) {
        if self != Self::Undefined {
            *pending = Some(self);
        }
    }

    fn parse(value: &str) -> Self {
        match value {
            "normal" => Self::Normal,
            "bottom-up" => Self::BottomUp,
            "left-up" => Self::LeftUp,
            "right-up" => Self::RightUp,
            _ => Self::Undefined,
        }
    }
}

/// Select policy independently of renderer readiness: deferred applications
/// still retain the latest observation, while a lock retains the applied one.
pub(super) fn select_rotation(
    latest: OutputTransform,
    locked: Option<OutputTransform>,
) -> OutputTransform {
    locked.unwrap_or(latest)
}

/// One byte: the quarter turns a rotation lock keeps back, 0 for none.
pub(super) const OFFER_CHANNEL: &std::ffi::CStr = c"denial/rotation_offer";
/// One byte: the offer the user took.
pub(super) const ACCEPT_CHANNEL: &str = "denial/rotation_accept";

/// Quarter turns from the [applied] rotation to the way the device is [held]
/// that a rotation lock keeps back. The shell offers them as one tap.
pub(super) fn offered_turns(applied: OutputTransform, held: OutputTransform, locked: bool) -> u8 {
    const fn turns(rotation: OutputTransform) -> u8 {
        match rotation {
            OutputTransform::Rotate90 => 1,
            OutputTransform::Rotate180 => 2,
            OutputTransform::Rotate270 => 3,
            _ => 0,
        }
    }
    if locked {
        (turns(held) + 4 - turns(applied)) % 4
    } else {
        0
    }
}

/// How long a panel's wake waits for the device's orientation at most.
const WAKE_BOUND: Duration = Duration::from_millis(150);

/// A panel the sensor turns wakes the way the device is held now. The
/// sensor is released while the panel is dark, so the wake claims it again,
/// and the wake frame waits for that claim's reading, at most WAKE_BOUND,
/// while Flutter draws it. steinerd and iio-sensor-proxy answer a claim
/// that starts the sensor once it has read; an older steinerd answers with
/// the last reading, and the panel turns after it lights, as it did before.
#[derive(Debug, Default)]
pub(super) struct WakeOrientation {
    /// The sensor has read an orientation: a device without one never
    /// holds a wake.
    reads: bool,
    hold: Option<WakeHold>,
}

#[derive(Clone, Copy, Debug)]
struct WakeHold {
    until: Instant,
    /// The claim's reading came: what it asks for is applied before the
    /// panel lights.
    answered: bool,
}

impl WakeOrientation {
    /// The wake claimed the sensor.
    pub(super) fn begin(&mut self, now: Instant) {
        if self.reads {
            self.hold = Some(WakeHold {
                until: now + WAKE_BOUND,
                answered: false,
            });
        }
    }

    /// A message from the sensor, a reading or the news that none comes.
    pub(super) fn note(&mut self, orientation: Orientation) {
        self.reads |= orientation != Orientation::Undefined;
        if let Some(hold) = self.hold.as_mut() {
            hold.answered = true;
        }
    }

    /// Wake frames of panels the sensor turns wait.
    pub(super) fn holds(&self, now: Instant) -> bool {
        self.hold.is_some_and(|hold| now < hold.until)
    }

    /// The claim's reading came while the wake waits.
    pub(super) fn answered(&self) -> bool {
        self.hold.is_some_and(|hold| hold.answered)
    }

    /// The panel can light as the reading asks.
    pub(super) fn end(&mut self) {
        self.hold = None;
    }

    pub(super) fn expire(&mut self, now: Instant) {
        if self.hold.is_some() && !self.holds(now) {
            debug!("the orientation sensor did not read before the wake bound");
            self.hold = None;
        }
    }

    pub(super) fn limit_dispatch_timeout(&self, now: Instant, timeout: Duration) -> Duration {
        self.hold.map_or(timeout, |hold| {
            timeout.min(hold.until.saturating_duration_since(now))
        })
    }
}

/// How long a turn waits for a composed frame at most.
const COMPOSE_BOUND: Duration = Duration::from_millis(150);

/// A turn draws the old screen turning out, which takes a frame composed
/// whole. An output that rests on a direct frame has none (its wallpaper or
/// window is on a plane of its own), so the turn first asks for one and
/// waits for it, at most COMPOSE_BOUND.
#[derive(Debug, Default)]
pub(super) struct TurnFrame {
    until: Option<Instant>,
}

impl TurnFrame {
    /// Whether the turn still waits, `direct` while an output that turns
    /// rests on a direct frame.
    pub(super) fn waits(&mut self, now: Instant, direct: bool) -> bool {
        direct && now < *self.until.get_or_insert(now + COMPOSE_BOUND)
    }

    /// The turn began, or none is asked for any more. Whether one waited.
    pub(super) fn end(&mut self) -> bool {
        self.until.take().is_some()
    }

    pub(super) fn limit_dispatch_timeout(&self, now: Instant, timeout: Duration) -> Duration {
        match self.until {
            // Past the bound the turn waits for a frame in flight, whose
            // flip wakes the loop.
            Some(until) if now < until => timeout.min(until.duration_since(now)),
            _ => timeout,
        }
    }
}

impl Reading for Orientation {
    const SENSOR: &'static str = "orientation";
    const PRESENT: &'static str = "HasOrientation";
    const PROPERTY: &'static str = "Orientation";
    // Names the edge which points upward in the same words.
    const PROXY: ProxySensor = ProxySensor {
        claim: "ClaimAccelerometer",
        release: "ReleaseAccelerometer",
        present: "HasAccelerometer",
        property: "AccelerometerOrientation",
        requires: None,
    };
    const NONE: Self = Self::Undefined;

    type Value = String;

    fn read(value: String) -> Self {
        Self::parse(&value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_waits_for_a_composed_frame_within_its_bound() {
        let now = Instant::now();
        let mut frame = TurnFrame::default();
        // A composed frame shows: the turn begins at once.
        assert!(!frame.waits(now, false));
        assert!(!frame.end());

        assert!(frame.waits(now, true));
        let later = now + COMPOSE_BOUND / 2;
        assert!(frame.waits(later, true));
        assert_eq!(
            frame.limit_dispatch_timeout(later, Duration::from_secs(1)),
            COMPOSE_BOUND / 2
        );
        // The composed frame came.
        assert!(!frame.waits(later, false));
        assert!(frame.end());

        // None came: the turn begins without it.
        assert!(frame.waits(now, true));
        assert!(!frame.waits(now + COMPOSE_BOUND, true));
        assert_eq!(
            frame.limit_dispatch_timeout(now + COMPOSE_BOUND, Duration::from_secs(1)),
            Duration::from_secs(1)
        );
        assert!(frame.end());
        assert_eq!(
            frame.limit_dispatch_timeout(now, Duration::from_secs(1)),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn rotation_lock_coalescing_keeps_valid_reading_before_service_loss() {
        let mut pending = None;
        Orientation::Undefined.update_pending(&mut pending);
        assert_eq!(pending, None);
        Orientation::LeftUp.update_pending(&mut pending);
        Orientation::RightUp.update_pending(&mut pending);
        Orientation::Undefined.update_pending(&mut pending);
        assert_eq!(pending, Some(Orientation::RightUp));
    }

    #[test]
    fn rotation_lock_keeps_latest_valid_reading_for_unlock() {
        let frozen = OutputTransform::Rotate90;
        let mut latest = frozen;
        Orientation::BottomUp.update_rotation(&mut latest);
        assert_eq!(select_rotation(latest, Some(frozen)), frozen);
        Orientation::RightUp.update_rotation(&mut latest);
        Orientation::Undefined.update_rotation(&mut latest);
        assert_eq!(select_rotation(latest, Some(frozen)), frozen);
        assert_eq!(select_rotation(latest, None), OutputTransform::Rotate270);
        Orientation::Normal.update_rotation(&mut latest);
        assert_eq!(select_rotation(latest, None), OutputTransform::Normal);
    }

    #[test]
    fn a_lock_offers_the_turn_from_the_screen_to_the_hand() {
        use OutputTransform::{Normal, Rotate90, Rotate180, Rotate270};
        assert_eq!(offered_turns(Normal, Normal, true), 0);
        assert_eq!(offered_turns(Normal, Rotate90, true), 1);
        assert_eq!(offered_turns(Normal, Rotate270, true), 3);
        assert_eq!(offered_turns(Rotate90, Normal, true), 3);
        assert_eq!(offered_turns(Rotate270, Rotate90, true), 2);
        assert_eq!(offered_turns(Rotate90, Rotate180, true), 1);
        assert_eq!(offered_turns(Normal, Rotate90, false), 0);
    }

    #[test]
    fn a_wake_waits_for_the_claims_reading_within_its_bound() {
        let start = Instant::now();
        let mut wake = WakeOrientation::default();
        // Nothing read yet: a device without a sensor never waits.
        wake.begin(start);
        assert!(!wake.holds(start));
        wake.note(Orientation::Undefined);
        wake.begin(start);
        assert!(!wake.holds(start));

        wake.note(Orientation::Normal);
        wake.begin(start);
        assert!(wake.holds(start) && !wake.answered());
        assert_eq!(
            wake.limit_dispatch_timeout(start, Duration::from_secs(1)),
            WAKE_BOUND
        );
        wake.note(Orientation::LeftUp);
        assert!(wake.holds(start) && wake.answered());
        wake.end();
        assert!(!wake.holds(start));

        // A sensor that does not read in time lets the panel light.
        wake.begin(start);
        wake.expire(start + WAKE_BOUND / 2);
        assert!(wake.holds(start + WAKE_BOUND / 2));
        assert!(!wake.holds(start + WAKE_BOUND));
        wake.expire(start + WAKE_BOUND);
        assert!(!wake.answered());
        assert_eq!(
            wake.limit_dispatch_timeout(start, Duration::from_secs(1)),
            Duration::from_secs(1)
        );

        // The news that no reading comes ends the wait too.
        wake.begin(start);
        wake.note(Orientation::Undefined);
        assert!(wake.answered());
    }

    #[test]
    fn physical_edge_orientation_uses_wayland_rotation_direction() {
        assert_eq!(
            Orientation::LeftUp.output_rotation(),
            OutputTransform::Rotate90
        );
        assert_eq!(
            Orientation::RightUp.output_rotation(),
            OutputTransform::Rotate270
        );
    }
}
