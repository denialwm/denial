//! Which way up the device is held, from steinerd or iio-sensor-proxy.

use std::time::{Duration, Instant};

use denial_core::topology::{OutputId, OutputTransform};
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

/// How long a turn asks for a composed frame at most.
const COMPOSE_BOUND: Duration = Duration::from_millis(150);

/// How long an output that is about to turn draws nothing new at most. A turn
/// begins well before; a frame that never ends elsewhere must not freeze it.
const HOLD_BOUND: Duration = Duration::from_millis(500);

/// How far an output is with its frames.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct OutputFrames {
    /// One is being drawn.
    pub(super) drawing: bool,
    /// One is drawn and waits to be shown.
    pub(super) queued: bool,
    /// The newest one drawn went direct.
    pub(super) direct: bool,
}

/// A turn that is asked for and has not begun. It begins once the outputs
/// that turn show their last frame, so they start no other meanwhile: a
/// client that draws at every refresh would keep one on its way for good.
///
/// It draws the old screen turning out, which takes a frame composed whole.
/// An output whose newest frame went direct has none (its wallpaper or
/// window is on a plane of its own), so that output draws one more,
/// composed. Should none come within COMPOSE_BOUND, the turn begins
/// without it.
#[derive(Debug, Default)]
pub(super) struct PendingTurn(Option<AskedTurn>);

#[derive(Debug)]
struct AskedTurn {
    at: Instant,
    outputs: Vec<OutputId>,
    /// Set once an output could draw the composed frame.
    compose_until: Option<Instant>,
}

impl PendingTurn {
    /// `outputs` turn as soon as they can.
    pub(super) fn ask(&mut self, now: Instant, outputs: impl IntoIterator<Item = OutputId>) {
        let turn = self.0.get_or_insert_with(|| AskedTurn {
            at: now,
            outputs: Vec::new(),
            compose_until: None,
        });
        turn.outputs.clear();
        turn.outputs.extend(outputs);
    }

    /// Whether `output` is about to turn: it draws composed frames only.
    pub(super) fn turns(&self, output: OutputId) -> bool {
        self.0
            .as_ref()
            .is_some_and(|turn| turn.outputs.contains(&output))
    }

    /// Whether `output` needs one more frame, a composed one, to turn.
    pub(super) fn composes(&self, now: Instant, output: OutputId, frames: OutputFrames) -> bool {
        self.0.as_ref().is_some_and(|turn| {
            turn.outputs.contains(&output)
                && frames.direct
                && !frames.drawing
                && turn.compose_until.is_none_or(|until| now < until)
        })
    }

    /// Whether `output` starts no frame until it turned, within HOLD_BOUND.
    pub(super) fn holds(
        &self,
        now: Instant,
        output: OutputId,
        frames: impl FnOnce() -> OutputFrames,
    ) -> bool {
        self.0
            .as_ref()
            .is_some_and(|turn| now < turn.at + HOLD_BOUND && turn.outputs.contains(&output))
            && !self.composes(now, output, frames())
    }

    /// Whether a turn is asked for and begins now, `outputs` being all there
    /// are. The renderer takes the new geometry between two frames; one that
    /// another output draws ends on its own, and what that output still has
    /// to show does not matter.
    pub(super) fn begins(
        &mut self,
        now: Instant,
        outputs: impl IntoIterator<Item = (OutputId, OutputFrames)>,
    ) -> bool {
        if self.0.is_none() {
            return false;
        }
        let mut begins = true;
        for (output, frames) in outputs {
            let composes = self.composes(now, output, frames);
            if composes && let Some(turn) = self.0.as_mut() {
                turn.compose_until.get_or_insert(now + COMPOSE_BOUND);
            }
            begins &= !composes && !frames.drawing && !(frames.queued && self.turns(output));
        }
        begins
    }

    /// The turn began, or none is asked for any more. When it was asked for,
    /// if one was.
    pub(super) fn end(&mut self) -> Option<Instant> {
        self.0.take().map(|turn| turn.at)
    }

    pub(super) fn limit_dispatch_timeout(&self, now: Instant, timeout: Duration) -> Duration {
        match self.0.as_ref().and_then(|turn| turn.compose_until) {
            // Past the bound the turn waits for a frame on its way, whose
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

    const PANEL: OutputId = OutputId(1);
    const MONITOR: OutputId = OutputId(2);
    const REFRESH: Duration = Duration::from_nanos(16_666_667);

    /// An output whose client draws at every refresh. A frame is drawn during
    /// one refresh, waits during the next and shows with the one after.
    #[derive(Clone, Copy, Default)]
    struct BusyOutput {
        /// Whether each went direct, `None` where there is no frame.
        drawing: Option<bool>,
        in_flight: Option<bool>,
        shown: bool,
    }

    impl BusyOutput {
        fn direct() -> Self {
            Self {
                drawing: Some(true),
                in_flight: Some(true),
                shown: true,
            }
        }

        fn frames(self) -> OutputFrames {
            OutputFrames {
                drawing: self.drawing.is_some(),
                queued: self.in_flight.is_some(),
                direct: self.in_flight.unwrap_or(self.shown),
            }
        }

        /// The flip in the middle of a refresh, and the frame drawn since.
        fn flip(&mut self) {
            self.shown = self.in_flight.take().unwrap_or(self.shown);
            self.in_flight = self.drawing.take();
        }

        /// The next tick. A turn that waits composes every frame.
        fn tick(&mut self, turn: &PendingTurn, now: Instant, output: OutputId, direct: bool) {
            if !turn.holds(now, output, || self.frames()) {
                self.drawing = Some(direct && !turn.turns(output));
            }
        }
    }

    /// The refreshes a turn asked of a busy panel waits, beside a monitor
    /// just as busy.
    fn refreshes_until_the_turn(mut panel: BusyOutput, direct: bool) -> u32 {
        let mut now = Instant::now();
        let mut turn = PendingTurn::default();
        let mut monitor = BusyOutput {
            drawing: Some(false),
            in_flight: Some(false),
            shown: false,
        };
        turn.ask(now, [PANEL]);
        for refresh in 1..=60 {
            now += REFRESH;
            panel.flip();
            monitor.flip();
            if turn.begins(now, [(PANEL, panel.frames()), (MONITOR, monitor.frames())]) {
                assert!(!panel.shown, "the turn has a composed frame to turn out");
                return refresh;
            }
            panel.tick(&turn, now, PANEL, direct);
            monitor.tick(&turn, now, MONITOR, false);
            assert!(monitor.drawing.is_some(), "the monitor never waits");
        }
        panic!("the turn never began");
    }

    #[test]
    fn a_turn_begins_while_a_client_draws_at_every_refresh() {
        // Left to itself the client always has a frame on its way.
        let mut panel = BusyOutput::direct();
        let idle = PendingTurn::default();
        for _ in 0..600 {
            panel.flip();
            assert!(panel.frames().queued);
            panel.tick(&idle, Instant::now(), PANEL, true);
        }
        let composed = BusyOutput {
            drawing: Some(false),
            in_flight: Some(false),
            shown: false,
        };
        // The frame in flight and the one being drawn show, no other.
        assert_eq!(refreshes_until_the_turn(composed, false), 2);
        // One more, composed, for a client on a plane of its own.
        assert_eq!(refreshes_until_the_turn(BusyOutput::direct(), true), 3);
    }

    #[test]
    fn a_turn_asks_for_a_composed_frame_within_its_bound() {
        let now = Instant::now();
        let direct = OutputFrames {
            direct: true,
            ..OutputFrames::default()
        };
        let second = Duration::from_secs(1);
        let mut turn = PendingTurn::default();
        assert!(!turn.begins(now, [(PANEL, direct)]));
        turn.ask(now, [PANEL]);

        assert!(!turn.begins(now, [(PANEL, direct)]));
        let later = now + COMPOSE_BOUND / 2;
        assert!(turn.composes(later, PANEL, direct));
        assert!(!turn.holds(later, PANEL, || direct));
        assert_eq!(
            turn.limit_dispatch_timeout(later, second),
            COMPOSE_BOUND / 2
        );

        // None came: the turn begins without it, once nothing is on its way.
        let late = now + COMPOSE_BOUND;
        assert!(turn.holds(late, PANEL, || direct));
        assert_eq!(turn.limit_dispatch_timeout(late, second), second);
        let queued = OutputFrames {
            queued: true,
            ..direct
        };
        assert!(!turn.begins(late, [(PANEL, queued)]));
        assert!(turn.begins(late, [(PANEL, direct)]));
        assert_eq!(turn.end(), Some(now));
    }

    #[test]
    fn a_turn_taken_back_holds_nothing() {
        let now = Instant::now();
        let mut turn = PendingTurn::default();
        let composed = OutputFrames {
            queued: true,
            ..OutputFrames::default()
        };
        turn.ask(now, [PANEL]);
        assert!(!turn.begins(now, [(PANEL, composed)]));
        assert!(turn.holds(now, PANEL, || composed));
        assert!(!turn.holds(now, MONITOR, || composed));

        // Asked again on every pass, the turn still counts from the first.
        turn.ask(now + REFRESH, [PANEL]);
        assert_eq!(turn.end(), Some(now));
        assert!(!turn.turns(PANEL));
        assert!(!turn.holds(now, PANEL, || composed));
        assert_eq!(turn.end(), None);
    }

    #[test]
    fn only_a_frame_being_drawn_elsewhere_delays_a_turn() {
        let now = Instant::now();
        let mut turn = PendingTurn::default();
        // The panel is off: it has no frames.
        turn.ask(now, [PANEL]);
        let off = (PANEL, OutputFrames::default());
        let drawing = OutputFrames {
            drawing: true,
            queued: true,
            direct: true,
        };
        let shows_later = OutputFrames {
            drawing: false,
            ..drawing
        };
        assert!(!turn.begins(now, [off, (MONITOR, drawing)]));
        assert!(turn.begins(now, [off, (MONITOR, shows_later)]));

        // One that never ends there leaves the panel drawing, and the turn
        // waiting.
        assert!(turn.holds(now, PANEL, OutputFrames::default));
        let late = now + HOLD_BOUND;
        assert!(!turn.holds(late, PANEL, OutputFrames::default));
        assert!(!turn.begins(late, [off, (MONITOR, drawing)]));
        assert!(turn.begins(late, [off, (MONITOR, shows_later)]));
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
