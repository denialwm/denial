//! Optional hapticd client. No hardware access or D-Bus waits on the UI thread.
//!
//! A tick, click or heavy click plays the actuator's stored waveform of that
//! name when hapticd has one (hapticd's README names them for every phone),
//! and a timed pattern otherwise. The names are asked for on every prewarm
//! and again, at most every few seconds, while a touch finds no effect, since
//! an actuator can appear after Denial starts (the Pixel 6's loads firmware).
//!
//! The shell sends the user's vibration strength; zero turns Denial's
//! vibration off, its own fingerprint rejection included. A notification that
//! vibrates in place of its sound has a strength of its own.
use std::{
    collections::HashSet,
    io,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};
use tracing::{debug, info};
use zbus::proxy::CacheProperties;
use zbus::{Connection, Proxy, proxy::Builder as ProxyBuilder};

const SERVICE: &str = "org.hapticd";
const PATH: &str = "/org/hapticd/Haptics";
const INTERFACE: &str = "org.hapticd.Haptics1";
const MAX_AGE: Duration = Duration::from_millis(200);
const TAP_GAP: Duration = Duration::from_millis(18);
/// From the start of one notification's vibration to the next at the soonest.
const NOTIFICATION_GAP: Duration = Duration::from_secs(2);
/// How long a list without the wanted effect stands before it is asked for
/// again.
const LIST_AGAIN: Duration = Duration::from_secs(5);
/// The strength the shell sends, in percent of the calibrated feel.
const DEFAULT_STRENGTH: u8 = 100;
const MAX_STRENGTH: u8 = 200;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Prewarm,
    /// Light: keys, detents, limits.
    Tick,
    /// A press or a confirm. The shell's original tap.
    Click,
    /// A firm confirm: a long press taking hold, a rejected PIN.
    HeavyClick,
    /// Very faint: a finger sliding across keys.
    TextureTick,
    FingerprintRejected,
    /// A notification, at this percent of full strength.
    Notification(u8),
}

impl Kind {
    /// Feedback for a touch, held back while another just played.
    fn is_tap(self) -> bool {
        matches!(
            self,
            Kind::Tick | Kind::Click | Kind::HeavyClick | Kind::TextureTick
        )
    }

    /// The stored effect it plays where the actuator has one.
    fn effect(self) -> Option<&'static str> {
        match self {
            Kind::Tick => Some("tick"),
            Kind::Click => Some("click"),
            Kind::HeavyClick => Some("heavy-click"),
            Kind::TextureTick => Some("texture-tick"),
            Kind::Prewarm | Kind::FingerprintRejected | Kind::Notification(_) => None,
        }
    }
}

pub struct Request {
    pub kind: Kind,
    created: Instant,
}

pub struct HapticsClient {
    sender: Option<async_channel::Sender<Request>>,
    worker: Option<denial_platform::services::Task<()>>,
    /// Percent of the calibrated feel; zero is off.
    strength: Arc<AtomicU8>,
}

impl HapticsClient {
    pub fn new() -> io::Result<Self> {
        let (sender, receiver) = async_channel::bounded(4);
        let strength = Arc::new(AtomicU8::new(DEFAULT_STRENGTH));
        let worker = denial_platform::services::spawn(run(receiver, strength.clone()))?;
        let client = Self {
            sender: Some(sender),
            worker: Some(worker),
            strength,
        };
        client.submit(Kind::Prewarm);
        Ok(client)
    }

    pub fn handle_packet(&self, packet: &[u8]) -> Result<(), &'static str> {
        match decode(packet)? {
            Packet::Play(kind) => self.submit(kind),
            Packet::Strength(percent) => self.strength.store(percent, Ordering::Relaxed),
        }
        Ok(())
    }

    pub fn fingerprint_rejected(&self) {
        self.submit(Kind::FingerprintRejected);
    }

    /// Vibrates for a notification at `strength`, 0 to 1.
    pub fn notification(&self, strength: f64) {
        self.submit(Kind::Notification(
            (strength.clamp(0.0, 1.0) * 100.0).round() as u8,
        ));
    }

    fn submit(&self, kind: Kind) {
        if kind != Kind::Prewarm && self.percent(kind) == 0 {
            return;
        }
        if let Some(sender) = &self.sender {
            // Dropping feedback under overload is preferable to delayed taps.
            let _ = sender.try_send(Request {
                kind,
                created: Instant::now(),
            });
        }
    }

    fn percent(&self, kind: Kind) -> u8 {
        percent(kind, &self.strength)
    }

    #[cfg(test)]
    pub fn recording() -> (Self, async_channel::Receiver<Request>) {
        let (sender, receiver) = async_channel::bounded(4);
        (
            Self {
                sender: Some(sender),
                worker: None,
                strength: Arc::new(AtomicU8::new(DEFAULT_STRENGTH)),
            },
            receiver,
        )
    }
}

impl Drop for HapticsClient {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            async_io::block_on(worker.cancel());
        }
    }
}

enum Packet {
    Play(Kind),
    /// Percent of the calibrated feel; zero is off.
    Strength(u8),
}

fn decode(packet: &[u8]) -> Result<Packet, &'static str> {
    match packet {
        [0] => Ok(Packet::Play(Kind::Prewarm)),
        [1] => Ok(Packet::Play(Kind::Click)),
        [2] => Ok(Packet::Play(Kind::Tick)),
        [3] => Ok(Packet::Play(Kind::HeavyClick)),
        [4, percent] => Ok(Packet::Strength((*percent).min(MAX_STRENGTH))),
        [5] => Ok(Packet::Play(Kind::TextureTick)),
        _ => Err(
            "haptics expects prewarm=0, click=1, tick=2, heavy click=3, texture tick=5, or 4 and a strength percent",
        ),
    }
}

/// What plays without a stored effect. Every touch kind keeps the one tap
/// phones had before the kinds, so a phone without effects feels the same.
fn pattern(kind: Kind) -> &'static [(u32, f64)] {
    match kind {
        Kind::Prewarm => &[],
        Kind::Tick | Kind::Click | Kind::HeavyClick => &[(15, 0.3)],
        // Shorter and fainter, for a swipe crossing a key every few
        // tens of milliseconds.
        Kind::TextureTick => &[(10, 0.15)],
        Kind::FingerprintRejected => &[(35, 0.7), (60, 0.0), (35, 0.7)],
        // Android's default for a notification.
        Kind::Notification(_) => &[(350, 1.0), (250, 0.0), (350, 1.0)],
    }
}

/// How strongly `kind` plays, in percent, when touches play at `strength`.
fn percent(kind: Kind, strength: &AtomicU8) -> u8 {
    match kind {
        Kind::Notification(percent) => percent,
        _ => strength.load(Ordering::Relaxed),
    }
}

/// `kind`'s pattern at `percent` strength. Durations stay: a motor needs
/// its time to spin up, so only the intensity follows the user.
fn scaled(kind: Kind, percent: u8) -> Vec<(u32, f64)> {
    let factor = f64::from(percent) / 100.0;
    pattern(kind)
        .iter()
        .map(|&(ms, level)| (ms, (level * factor).min(1.0)))
        .collect()
}

/// The intensity a stored effect is asked to play at. Its calibrated feel
/// is 1.0, the most hapticd takes, so strength above 100 % only reaches
/// patterns.
fn effect_intensity(percent: u8) -> f64 {
    (f64::from(percent) / 100.0).min(1.0)
}

/// The stored effect to play for `kind`, when the actuator has it.
fn stored(kind: Kind, effects: Option<&HashSet<String>>) -> Option<&'static str> {
    kind.effect()
        .filter(|name| effects.is_some_and(|effects| effects.contains(*name)))
}

async fn run(receiver: async_channel::Receiver<Request>, strength: Arc<AtomicU8>) {
    let mut connection: Option<Connection> = None;
    let mut proxy: Option<Proxy<'static>> = None;
    let mut retry_after = Instant::now();
    let mut last_tap = None;
    let mut rejection_until = None;
    let mut notification_until = None;
    // The default actuator's stored effects and when they were asked for.
    let mut effects: Option<HashSet<String>> = None;
    let mut listed_at = Instant::now();
    while let Ok(request) = receiver.recv().await {
        let now = Instant::now();
        if now < retry_after
            || (request.kind != Kind::Prewarm && now.duration_since(request.created) > MAX_AGE)
        {
            continue;
        }
        if request.kind.is_tap()
            && (last_tap.is_some_and(|last| now.duration_since(last) < TAP_GAP)
                || rejection_until.is_some_and(|until| now < until))
        {
            continue;
        }
        // Those that arrive together vibrate once.
        if matches!(request.kind, Kind::Notification(_))
            && notification_until.is_some_and(|until| now < until)
        {
            continue;
        }
        let result = async {
            if connection.as_ref().is_none_or(Connection::is_closed) {
                proxy = None;
                effects = None;
                connection = Some(denial_platform::bus::system().await?);
            }
            let active_proxy = match proxy.as_ref() {
                Some(active) => active,
                None => {
                    let created = ProxyBuilder::<Proxy<'static>>::new(connection.as_ref().unwrap())
                        .destination(SERVICE)?
                        .path(PATH)?
                        .interface(INTERFACE)?
                        .cache_properties(CacheProperties::No)
                        .build()
                        .await?;
                    proxy.insert(created)
                }
            };
            if request.kind == Kind::Prewarm {
                // A harmless property read also activates the optional daemon.
                let _: u32 = active_proxy.get_property("MaxDurationMs").await?;
                effects = Some(list_effects(active_proxy).await);
                listed_at = Instant::now();
            } else if request.created.elapsed() <= MAX_AGE {
                let percent = percent(request.kind, &strength);
                if percent == 0 {
                    return Ok(());
                }
                let wanted = stored(request.kind, effects.as_ref());
                let played = match wanted {
                    Some(name) => active_proxy
                        .call::<_, _, u64>("PlayEffect", &("", name, effect_intensity(percent)))
                        .await
                        .inspect_err(|error| {
                            debug!(%error, name, "stored haptic effect refused");
                            // Gone with its actuator; asked for again later.
                            if let Some(effects) = effects.as_mut() {
                                effects.remove(name);
                            }
                        })
                        .ok(),
                    None => None,
                };
                let id: u64 = match played {
                    Some(id) => id,
                    None => {
                        active_proxy
                            .call("PlayPattern", &("", scaled(request.kind, percent)))
                            .await?
                    }
                };
                // A touch that wanted an effect and found none asks for the
                // list again, after playing so the touch never waits on it.
                if request.kind.effect().is_some()
                    && wanted.is_none()
                    && listed_at.elapsed() >= LIST_AGAIN
                {
                    effects = Some(list_effects(active_proxy).await);
                    listed_at = Instant::now();
                }
                match request.kind {
                    Kind::FingerprintRejected => {
                        rejection_until = Some(Instant::now() + Duration::from_millis(130));
                        info!(effect_id = id, "fingerprint rejection haptic accepted");
                    }
                    Kind::Notification(_) => {
                        notification_until = Some(Instant::now() + NOTIFICATION_GAP);
                    }
                    _ => last_tap = Some(Instant::now()),
                }
            }
            zbus::Result::Ok(())
        }
        .await;
        if let Err(error) = result {
            debug!(%error, "optional hapticd service unavailable");
            proxy = None;
            connection = None;
            retry_after = Instant::now() + Duration::from_secs(1);
        }
    }
    // Dropping this handle keeps the shared system bus open for other clients.
}

/// The default actuator's stored effects; none from a hapticd too old to
/// have them or an actuator without them.
async fn list_effects(proxy: &Proxy<'_>) -> HashSet<String> {
    match proxy.call::<_, _, Vec<String>>("ListEffects", &("",)).await {
        Ok(names) => names.into_iter().collect(),
        Err(error) => {
            debug!(%error, "no stored haptic effects");
            HashSet::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_valid_shell_packets_request_taps() {
        let (client, receiver) = HapticsClient::recording();
        for invalid in [&[][..], &[4][..], &[6][..], &[1, 0][..]] {
            assert!(client.handle_packet(invalid).is_err());
        }
        assert!(receiver.try_recv().is_err());
        client.handle_packet(&[0]).unwrap();
        client.handle_packet(&[1]).unwrap();
        client.handle_packet(&[2]).unwrap();
        client.handle_packet(&[3]).unwrap();
        assert_eq!(receiver.recv_blocking().unwrap().kind, Kind::Prewarm);
        assert_eq!(receiver.recv_blocking().unwrap().kind, Kind::Click);
        assert_eq!(receiver.recv_blocking().unwrap().kind, Kind::Tick);
        assert_eq!(receiver.recv_blocking().unwrap().kind, Kind::HeavyClick);
        client.handle_packet(&[5]).unwrap();
        assert_eq!(receiver.recv_blocking().unwrap().kind, Kind::TextureTick);
        assert!(client.handle_packet(&[4]).is_err());
    }

    #[test]
    fn strength_scales_patterns_and_zero_turns_vibration_off() {
        let (client, receiver) = HapticsClient::recording();
        client.handle_packet(&[4, 0]).unwrap();
        client.handle_packet(&[1]).unwrap();
        client.fingerprint_rejected();
        client.handle_packet(&[0]).unwrap();
        // Off: only the prewarm goes through.
        assert_eq!(receiver.recv_blocking().unwrap().kind, Kind::Prewarm);
        assert!(receiver.try_recv().is_err());
        client.handle_packet(&[4, 255]).unwrap();
        assert_eq!(client.strength.load(Ordering::Relaxed), MAX_STRENGTH);
        assert_eq!(scaled(Kind::Click, 100), vec![(15, 0.3)]);
        assert_eq!(scaled(Kind::Click, 50), vec![(15, 0.15)]);
        assert_eq!(
            scaled(Kind::FingerprintRejected, 200),
            vec![(35, 1.0), (60, 0.0), (35, 1.0)]
        );
        assert_eq!(effect_intensity(50), 0.5);
        assert_eq!(effect_intensity(200), 1.0);
    }

    #[test]
    fn a_notification_vibrates_at_its_own_strength() {
        let (client, receiver) = HapticsClient::recording();
        // Without touch vibration too.
        client.handle_packet(&[4, 0]).unwrap();
        client.notification(0.0);
        client.notification(0.3);
        client.notification(7.0);
        let played = std::iter::from_fn(|| receiver.try_recv().ok());
        let kinds: Vec<Kind> = played.map(|request| request.kind).collect();
        assert_eq!(kinds, [Kind::Notification(30), Kind::Notification(100)]);
        assert_eq!(percent(kinds[0], &client.strength), 30);
        assert_eq!(
            scaled(kinds[0], 30),
            vec![(350, 0.3), (250, 0.0), (350, 0.3)]
        );
    }

    #[test]
    fn stored_effects_play_only_where_the_actuator_has_them() {
        let pixel: HashSet<String> = ["tick", "click", "heavy-click", "texture-tick"]
            .map(String::from)
            .into();
        assert_eq!(stored(Kind::Tick, Some(&pixel)), Some("tick"));
        assert_eq!(stored(Kind::HeavyClick, Some(&pixel)), Some("heavy-click"));
        assert_eq!(
            stored(Kind::TextureTick, Some(&pixel)),
            Some("texture-tick")
        );
        assert_eq!(stored(Kind::FingerprintRejected, Some(&pixel)), None);
        let only_click: HashSet<String> = ["click".to_owned()].into();
        assert_eq!(stored(Kind::Tick, Some(&only_click)), None);
        assert_eq!(stored(Kind::Click, None), None);
        // Without effects every touch kind is the tap phones had before.
        for kind in [Kind::Tick, Kind::Click, Kind::HeavyClick] {
            assert_eq!(pattern(kind), &[(15, 0.3)]);
        }
    }
    #[test]
    fn feedback_is_bounded_and_rejection_has_two_pulses() {
        let (client, receiver) = HapticsClient::recording();
        for _ in 0..1000 {
            client.fingerprint_rejected();
        }
        assert_eq!(std::iter::from_fn(|| receiver.try_recv().ok()).count(), 4);
        assert_eq!(
            pattern(Kind::FingerprintRejected),
            &[(35, 0.7), (60, 0.0), (35, 0.7)]
        );
        assert!(pattern(Kind::Click).iter().map(|s| s.0).sum::<u32>() < 20);
    }
}
