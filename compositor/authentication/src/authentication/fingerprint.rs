//! Optional fprintd verification, independent of the password conversation.
//!
//! Each scan uses the shared system-bus connection and is pinned to one daemon
//! owner and one lock epoch. Neither Flutter nor an unsolicited bus signal can
//! supply an authentication result. A scan leaves the reader claimed; it is
//! let go once its result is out and nothing else here needs it.
//!
//! Wrong fingers are counted here, where every reader's answer arrives. After
//! too many only a typed credential unlocks: any finger then opens the keypad,
//! whatever the reader says of it, and between scans the reader stays claimed
//! while the session is locked so no other client can try fingers.

use super::*;
use denial_platform::wakeup::Wakeup;
use futures_lite::{StreamExt, future};
use std::cell::Cell;
use tracing::debug;
#[cfg(test)]
use zbus::blocking::connection::Builder;
use zbus::blocking::{Connection, Proxy, proxy::Builder as ProxyBuilder};
use zbus::proxy::CacheProperties;
use zbus::zvariant::OwnedObjectPath;

const SERVICE: &str = "net.reactivated.Fprint";
const MANAGER: &str = "/net/reactivated/Fprint/Manager";
const DEVICE_INTERFACE: &str = "net.reactivated.Fprint.Device";
#[cfg(test)]
const CALL_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_UNAVAILABLE_RETRY: Duration = Duration::from_secs(30);
/// fprintd lists no reader, or none has a print: ask again after this, or at
/// the next lock. Each ask activates fprintd, so such a host is not polled.
const NO_PRINTS_RETRY: Duration = Duration::from_secs(300);
const WAKE_SETTLE_DELAY: Duration = Duration::ZERO;
/// A reader that listened this long before failing worked; it was the scan.
const HEALTHY_ARMED: Duration = Duration::from_millis(500);

#[derive(Clone, Copy)]
pub(super) enum PendingUnlock {
    Validated,
    Waking,
    Settling(Instant),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Verification {
    Match,
    NoMatch,
    Cancelled,
    Unavailable,
    /// fprintd lists no reader at all.
    NoReader,
    /// Every reader answered that the user has no enrolled print.
    NotEnrolled,
}

pub(super) trait FingerprintBackend {
    /// Match includes successful PAM account validation, not just a scan.
    /// `armed` runs once the reader is listening for a finger. `changed`
    /// wakes whenever the inputs of `cancelled` may have changed.
    fn verify(
        &mut self,
        armed: &dyn Fn(),
        scanning: &dyn Fn(bool),
        cancelled: &dyn Fn() -> bool,
        changed: &Wakeup,
    ) -> Verification;

    /// Keeps the reader claimed without scanning: fprintd serves one client
    /// at a time, so nothing else can try fingers on it meanwhile.
    fn hold(&mut self);

    /// Lets go of a reader that a scan or `hold` left claimed.
    fn release(&mut self);
}

#[derive(Default)]
pub(super) struct FprintBackend {
    /// The reader, still claimed after a scan: the worker acts on the result
    /// first, since fprintd answers VerifyStop only once its driver has
    /// cleaned up, then scans again, holds the reader or lets it go.
    claimed: Option<Proxy<'static>>,
}

impl FingerprintBackend for FprintBackend {
    fn verify(
        &mut self,
        armed: &dyn Fn(),
        scanning: &dyn Fn(bool),
        cancelled: &dyn Fn() -> bool,
        changed: &Wakeup,
    ) -> Verification {
        self.release();
        let result = (|| {
            let connection = denial_platform::bus::blocking_system()?;
            let result = verify_connection(&connection, armed, scanning, cancelled, changed);
            match result {
                Ok((verification, Some(device))) => {
                    self.claimed = Some(device);
                    Ok(verification)
                }
                result => result.map(|(verification, _)| verification),
            }
        })();
        match result {
            Ok(Verification::Match) if !cancelled() => {
                match PamBackend::load().and_then(|backend| backend.validate_account()) {
                    Ok(()) if !cancelled() => Verification::Match,
                    result => {
                        debug!(?result, "fingerprint account validation did not complete");
                        Verification::Unavailable
                    }
                }
            }
            Ok(result) => result,
            Err(error) => {
                debug!(%error, "fingerprint verification is unavailable");
                Verification::Unavailable
            }
        }
    }

    fn hold(&mut self) {
        if let Some(device) = &self.claimed {
            let _ = device.call::<_, _, ()>("VerifyStop", &());
            return;
        }
        let claimed = denial_platform::bus::blocking_system().and_then(|connection| {
            let device = find_reader(&connection, &|| false)?.ok();
            if let Some(device) = &device {
                device.call::<_, _, ()>("Claim", &("",))?;
            }
            Ok(device)
        });
        match claimed {
            Ok(device) => self.claimed = device,
            Err(error) => warn!(%error, "could not hold the fingerprint reader"),
        }
    }

    fn release(&mut self) {
        if let Some(device) = self.claimed.take() {
            stop_and_release(&device);
        }
    }
}

/// The verification, and the reader still claimed when it was reached: the
/// unlock or the rejection goes first and the reader is let go after it.
fn verify_connection(
    connection: &Connection,
    armed: &dyn Fn(),
    scanning: &dyn Fn(bool),
    cancelled: &dyn Fn() -> bool,
    changed: &Wakeup,
) -> zbus::Result<(Verification, Option<Proxy<'static>>)> {
    let device = match find_reader(connection, cancelled)? {
        Ok(device) => device,
        Err(verification) => return Ok((verification, None)),
    };
    device.call::<_, _, ()>("Claim", &("",))?;
    // Always stop/release, including cancellation, no-match, malformed
    // signals and VerifyStart failure. Connection close is the fallback.
    match verify_claimed_device(&device, armed, scanning, cancelled, changed) {
        Ok(verification) => Ok((verification, Some(device))),
        Err(error) => {
            stop_and_release(&device);
            Err(error)
        }
    }
}

/// The first reader that holds a print of this user, or why there is none.
fn find_reader(
    connection: &Connection,
    cancelled: &dyn Fn() -> bool,
) -> zbus::Result<Result<Proxy<'static>, Verification>> {
    if cancelled() {
        return Ok(Err(Verification::Cancelled));
    }
    let manager = ProxyBuilder::<Proxy<'_>>::new(connection)
        .destination(SERVICE)?
        .path(MANAGER)?
        .interface("net.reactivated.Fprint.Manager")?
        .cache_properties(CacheProperties::No)
        .build()?;
    // Activate fprintd before resolving its unique bus owner.
    let _: Vec<OwnedObjectPath> = manager.call("GetDevices", &())?;
    let bus = zbus::blocking::fdo::DBusProxy::new(connection)?;
    let owner = bus.get_name_owner(SERVICE.try_into()?)?;
    let manager = ProxyBuilder::<Proxy<'_>>::new(connection)
        .destination(owner.clone())?
        .path(MANAGER)?
        .interface("net.reactivated.Fprint.Manager")?
        .cache_properties(CacheProperties::No)
        .build()?;
    let devices: Vec<OwnedObjectPath> = manager.call("GetDevices", &())?;
    if devices.is_empty() {
        return Ok(Err(Verification::NoReader));
    }
    let mut unanswered = false;
    for path in devices {
        if cancelled() {
            return Ok(Err(Verification::Cancelled));
        }
        let device = Proxy::new(connection, owner.clone(), path, DEVICE_INTERFACE)?;
        // An empty username selects the authenticated bus caller, never an
        // environment variable or a username supplied by the shell.
        let fingers: Vec<String> = match fingerprint_settings::list_fingers(&device, "") {
            Ok(fingers) => fingers,
            Err(error) => {
                debug!(%error, "could not query fingerprint enrollment");
                unanswered = true;
                continue;
            }
        };
        if !fingers.is_empty() {
            return Ok(Ok(device));
        }
    }
    Ok(Err(if unanswered {
        Verification::Unavailable
    } else {
        Verification::NotEnrolled
    }))
}

fn stop_and_release(device: &Proxy<'_>) {
    let _ = device.call::<_, _, ()>("VerifyStop", &());
    let _ = device.call::<_, _, ()>("Release", &());
}

fn verify_claimed_device(
    device: &Proxy<'_>,
    armed: &dyn Fn(),
    scanning: &dyn Fn(bool),
    cancelled: &dyn Fn() -> bool,
    changed: &Wakeup,
) -> zbus::Result<Verification> {
    // Subscribe before starting, to retain even an immediate match. The proxy
    // filters sender, object path, interface and member against the pinned owner.
    let mut statuses = future::block_on(device.inner().receive_signal("VerifyStatus"))?;
    // Proxy properties are cached lazily; the stream is inert until the
    // first read initializes the cache. Older daemons may lack this property.
    let _ = device.get_property::<bool>("finger-present");
    let mut fingers = future::block_on(
        device
            .inner()
            .receive_property_changed::<bool>("finger-present"),
    );
    let mut owner_changes = future::block_on(device.inner().receive_owner_changed())?;
    if cancelled() {
        return Ok(Verification::Cancelled);
    }
    device.call::<_, _, ()>("VerifyStart", &("any",))?;
    info!("Denial fingerprint reader is ready");
    armed();
    loop {
        if cancelled() {
            return Ok(Verification::Cancelled);
        }
        enum ScanEvent {
            Status(Option<zbus::Message>),
            Owner,
            Finger(Option<bool>),
            Changed,
        }
        let event = future::block_on(future::race(
            future::race(async { ScanEvent::Status(statuses.next().await) }, async {
                owner_changes.next().await;
                ScanEvent::Owner
            }),
            future::race(
                async {
                    let value = match fingers.next().await {
                        Some(change) => change.get().await.ok(),
                        None => None,
                    };
                    ScanEvent::Finger(value)
                },
                async {
                    changed.wait().await;
                    ScanEvent::Changed
                },
            ),
        ));
        match event {
            ScanEvent::Status(Some(message)) => {
                let (status, done): (String, bool) = message.body().deserialize()?;
                if let Some(result) = classify_status(&status, done) {
                    return Ok(result);
                }
            }
            ScanEvent::Status(None) | ScanEvent::Owner | ScanEvent::Finger(None) => {
                return Ok(Verification::Unavailable);
            }
            ScanEvent::Finger(Some(present)) => scanning(present),
            ScanEvent::Changed => {}
        }
    }
}

fn classify_status(status: &str, done: bool) -> Option<Verification> {
    match (status, done) {
        ("verify-match", true) => Some(Verification::Match),
        ("verify-no-match", true) => Some(Verification::NoMatch),
        (
            "verify-retry-scan"
            | "verify-swipe-too-short"
            | "verify-finger-not-centered"
            | "verify-remove-and-retry"
            | "verify-too-fast",
            false,
        ) => None,
        // Unknown statuses and inconsistent completion flags fail closed.
        _ => Some(Verification::Unavailable),
    }
}

fn cancelled(shared: &SharedAuthentication, epoch: u64) -> bool {
    let state = lock_unpoisoned(&shared.state);
    state.stopping
        || state.lock_epoch != epoch
        || !state.fingerprint_offered
        || shared.fingerprint_covered.load(Ordering::Acquire)
        || !state.fingerprint_allowed()
        || !shared.locked.load(Ordering::Acquire)
}

/// Whom a scan serves: the lock screen of one lock, or one application
/// request while the session is unlocked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mode {
    Lock(u64),
    /// Too many wrong fingers in this lock: a touch only opens the keypad.
    Pin(u64),
    App(u64),
}

fn current_mode(shared: &SharedAuthentication, state: &AuthenticationState) -> Option<Mode> {
    if state.stopping || !state.fingerprint_configured() {
        return None;
    }
    if shared.locked.load(Ordering::Acquire) {
        if shared.fingerprint_covered.load(Ordering::Acquire) {
            return None;
        }
        // An application's request waits for the unlock.
        (state.fingerprint_unlock.is_none() && state.fingerprint_offered).then_some(
            if state.fingerprint_exhausted() {
                Mode::Pin(state.lock_epoch)
            } else {
                Mode::Lock(state.lock_epoch)
            },
        )
    } else {
        state
            .app_request
            .filter(|_| !state.fingerprint_exhausted())
            .map(Mode::App)
    }
}

fn mode_cancelled(shared: &SharedAuthentication, mode: Mode) -> bool {
    match mode {
        Mode::Lock(epoch) => cancelled(shared, epoch),
        Mode::Pin(_) | Mode::App(_) => {
            current_mode(shared, &lock_unpoisoned(&shared.state)) != Some(mode)
        }
    }
}

/// What the worker does next.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Step {
    Stop,
    Scan(Mode),
    /// Too many wrong fingers, and the keypad is open: keep the reader from
    /// everyone.
    Hold,
    /// Too many wrong fingers: an application asks for the PIN instead.
    Refuse(u64),
    Idle,
}

fn next_step(shared: &SharedAuthentication, state: &AuthenticationState) -> Step {
    if state.stopping {
        return Step::Stop;
    }
    if let Some(mode) = current_mode(shared, state) {
        return Step::Scan(mode);
    }
    if !state.fingerprint_exhausted() {
        return Step::Idle;
    }
    if shared.locked.load(Ordering::Acquire) {
        Step::Hold
    } else {
        state.app_request.map_or(Step::Idle, Step::Refuse)
    }
}

/// Waits until there is a scan to run, holding the reader or letting it go
/// meanwhile. None when the worker must stop.
fn next_scan(shared: &SharedAuthentication, backend: &mut impl FingerprintBackend) -> Option<Mode> {
    loop {
        let step = {
            let mut state = lock_unpoisoned(&shared.state);
            let step = next_step(shared, &state);
            match step {
                Step::Stop => return None,
                Step::Scan(mode) => return Some(mode),
                Step::Refuse(request) => {
                    state.app_request = None;
                    shared.push_app_event(
                        request,
                        AppFingerprintEvent::Done(AppFingerprintResult::Unavailable),
                    );
                    continue;
                }
                Step::Hold | Step::Idle => publish_wanted(shared, &mut state, false),
            }
            step
        };
        if step == Step::Hold {
            backend.hold();
        } else {
            backend.release();
        }
        let state = lock_unpoisoned(&shared.state);
        drop(
            shared
                .condition
                .wait_while(state, |state| next_step(shared, state) == step)
                .unwrap_or_else(|error| error.into_inner()),
        );
    }
}

/// A wrong finger counts whomever it was for, also when the scan's lock or
/// request ended meanwhile, so ending one early buys no free try. True when
/// it was one too many.
fn count_rejection(shared: &SharedAuthentication) -> bool {
    let mut state = lock_unpoisoned(&shared.state);
    state.fingerprint_rejections = state.fingerprint_rejections.saturating_add(1);
    if state.fingerprint_exhausted() {
        info!("too many wrong fingers; only the PIN or password unlocks");
        shared.push_event(credential_event(shared, &state));
        return true;
    }
    false
}

/// After too many wrong fingers the lock screen opens its keypad, lighting
/// the screen first where it is dark.
fn require_pin(shared: &SharedAuthentication, epoch: u64) {
    shared.fingerprint_pin_wake.store(true, Ordering::Release);
    publish_feedback(shared, epoch, "pin-required");
}

pub(super) fn run_worker(
    shared: &Arc<SharedAuthentication>,
    backend: &mut impl FingerprintBackend,
) {
    let mut previous_mode = None;
    let mut unavailable_attempts = 0u32;
    while let Some(mode) = next_scan(shared, backend) {
        if previous_mode != Some(mode) {
            unavailable_attempts = 0;
            previous_mode = Some(mode);
        }
        publish_wanted(shared, &mut lock_unpoisoned(&shared.state), true);
        let armed_at = Cell::new(None);
        let touch_at = Cell::new(None::<Instant>);
        let result = backend.verify(
            &|| {
                armed_at.set(Some(Instant::now()));
                publish_readiness(shared, true);
                if let Mode::App(request) = mode {
                    shared.push_app_event(request, AppFingerprintEvent::Ready);
                }
            },
            &|active| {
                if active && !mode_cancelled(shared, mode) {
                    touch_at.set(Some(Instant::now()));
                }
                publish_scanning(shared, active && !mode_cancelled(shared, mode));
            },
            &|| mode_cancelled(shared, mode),
            &shared.fingerprint_changed,
        );
        if let Some(touch) = touch_at.get() {
            info!(
                elapsed_ms = touch.elapsed().as_millis() as u64,
                ?result,
                "fingerprint touch through account validation"
            );
        }
        publish_scanning(shared, false);
        if result != Verification::Cancelled || armed_at.get().is_some() {
            lock_unpoisoned(&shared.state).fingerprint_tried = true;
        }
        // Between scans the reader is not listening; the sensor mark shows
        // that until the next attempt arms it.
        publish_readiness(shared, false);
        if matches!(result, Verification::NoReader | Verification::NotEnrolled) {
            forget_reader(shared);
        }
        let healthy = armed_at
            .get()
            .is_some_and(|armed| armed.elapsed() >= HEALTHY_ARMED);
        let epoch = match mode {
            Mode::Lock(epoch) => epoch,
            Mode::Pin(epoch) => {
                // Whose finger it was does not matter, so nothing says it.
                if matches!(result, Verification::Match | Verification::NoMatch) {
                    if !mode_cancelled(shared, mode) {
                        require_pin(shared, epoch);
                    }
                    unavailable_attempts = 0;
                    continue;
                }
                epoch
            }
            Mode::App(request) => {
                finish_app_scan(shared, request, result, healthy);
                if result == Verification::NoMatch {
                    count_rejection(shared);
                }
                continue;
            }
        };
        if result == Verification::Match && complete_match(shared, epoch) {
            info!("Denial fingerprint validated; waiting for display readiness");
            continue;
        }
        if result == Verification::NoMatch {
            let current = !cancelled(shared, epoch);
            if count_rejection(shared) {
                if current {
                    require_pin(shared, epoch);
                }
            } else if current {
                publish_feedback(shared, epoch, "no-match");
            }
            unavailable_attempts = 0;
            continue;
        }
        if mode_cancelled(shared, mode) {
            continue;
        }
        // A rejected scan, short of the limit, or a reader that listened
        // before it failed (a finger lifted too early) arms again at once.
        // Only a reader that fails before listening backs off, so a host
        // without a usable one is not polled continuously.
        let delay = match result {
            Verification::NoReader | Verification::NotEnrolled => {
                unavailable_attempts = 0;
                NO_PRINTS_RETRY
            }
            _ if healthy => {
                unavailable_attempts = 0;
                continue;
            }
            _ => {
                unavailable_attempts = unavailable_attempts.saturating_add(1);
                unavailable_retry(unavailable_attempts)
            }
        };
        backend.release();
        let state = lock_unpoisoned(&shared.state);
        let _ = shared
            .condition
            .wait_timeout_while(state, delay, |state| {
                !state.stopping
                    && state.lock_epoch == epoch
                    && shared.locked.load(Ordering::Acquire)
            })
            .unwrap_or_else(|error| error.into_inner());
    }
}

/// A rejected finger keeps the request; a match or a reader that failed
/// before it listened ends it. A request that ended meanwhile hears nothing.
fn finish_app_scan(
    shared: &SharedAuthentication,
    request: u64,
    result: Verification,
    healthy: bool,
) {
    let mut state = lock_unpoisoned(&shared.state);
    if current_mode(shared, &state) != Some(Mode::App(request)) {
        return;
    }
    let event = match result {
        Verification::NoMatch => {
            if let Some(haptics) = shared.haptics.get() {
                haptics.fingerprint_rejected();
            }
            shared.push_event(AuthenticationEvent {
                kind: AuthenticationEventKind::FingerprintFeedback,
                state: snapshot_locked(shared, &state, Instant::now()),
                message: "no-match".into(),
            });
            AppFingerprintEvent::Rejected
        }
        Verification::Match => AppFingerprintEvent::Done(AppFingerprintResult::Match),
        Verification::NoReader | Verification::NotEnrolled => {
            AppFingerprintEvent::Done(AppFingerprintResult::Unavailable)
        }
        Verification::Unavailable if !healthy => {
            AppFingerprintEvent::Done(AppFingerprintResult::Unavailable)
        }
        Verification::Unavailable | Verification::Cancelled => return,
    };
    if matches!(event, AppFingerprintEvent::Done(_)) {
        state.app_request = None;
        info!(?event, "application fingerprint verification ended");
    }
    shared.push_app_event(request, event);
}

/// The shell marks the sensor while the reader serves someone. Only a reader
/// that has armed is announced, as with readiness.
fn publish_wanted(shared: &SharedAuthentication, state: &mut AuthenticationState, wanted: bool) {
    if state.fingerprint_wanted != wanted {
        state.fingerprint_wanted = wanted;
        if state.fingerprint_known {
            shared.push_event(credential_event(shared, state));
        }
    }
}

/// The lock screen marks the sensor once a reader with enrolled prints has
/// armed, and shows whether it is listening right now.
fn publish_readiness(shared: &SharedAuthentication, ready: bool) {
    let mut state = lock_unpoisoned(&shared.state);
    if state.fingerprint_ready != ready || (ready && !state.fingerprint_known) {
        state.fingerprint_ready = ready;
        state.fingerprint_known |= ready;
        shared.push_event(credential_event(shared, &state));
    }
}

/// Nothing is left to touch the sensor for: the prints were deleted, or the
/// reader is gone. The lock screen stops marking it until a reader arms again.
fn forget_reader(shared: &SharedAuthentication) {
    let mut state = lock_unpoisoned(&shared.state);
    if state.fingerprint_known {
        state.fingerprint_known = false;
        shared.push_event(credential_event(shared, &state));
    }
}

/// Contact feedback is advisory; it never grants authentication.
fn publish_scanning(shared: &SharedAuthentication, scanning: bool) {
    let mut state = lock_unpoisoned(&shared.state);
    if state.fingerprint_scanning != scanning {
        state.fingerprint_scanning = scanning;
        shared.push_event(credential_event(shared, &state));
    }
}

/// The under-display sensor: the output it sits under, when the profile
/// names one, and where, as fractions of its panel in the panel's native
/// orientation, from the profile the fingerprint presentation also reads.
/// Hosts without one get no location.
pub(crate) fn sensor_profile() -> Option<(Option<String>, [f64; 4])> {
    #[derive(serde::Deserialize)]
    struct Profile {
        #[serde(default)]
        output: Option<String>,
        panel_width: u32,
        panel_height: u32,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    }
    let text = std::fs::read_to_string("/etc/denial/fingerprint.json").ok()?;
    let profile: Profile = serde_json::from_str(&text).ok()?;
    let (panel_width, panel_height) = (
        f64::from(profile.panel_width),
        f64::from(profile.panel_height),
    );
    (profile.width > 0
        && profile.height > 0
        && profile
            .x
            .checked_add(profile.width)
            .is_some_and(|right| right <= profile.panel_width)
        && profile
            .y
            .checked_add(profile.height)
            .is_some_and(|bottom| bottom <= profile.panel_height))
    .then(|| {
        let rect = [
            f64::from(profile.x) / panel_width,
            f64::from(profile.y) / panel_height,
            f64::from(profile.width) / panel_width,
            f64::from(profile.height) / panel_height,
        ];
        (profile.output, rect)
    })
}

fn unavailable_retry(attempts: u32) -> Duration {
    // The first attempt can precede logind/PolicyKit session activation.
    // Recover promptly from startup races without continuously polling hosts
    // that have no usable reader.
    if attempts <= 1 {
        return Duration::ZERO;
    }
    Duration::from_secs(1u64 << attempts.saturating_sub(2).min(5)).min(MAX_UNAVAILABLE_RETRY)
}

/// What the lock screen shows of a finger that did not unlock: `no-match`, or
/// `pin-required` to open its keypad.
fn publish_feedback(shared: &SharedAuthentication, epoch: u64, message: &str) {
    let state = lock_unpoisoned(&shared.state);
    if state.stopping || state.lock_epoch != epoch || !shared.locked.load(Ordering::Acquire) {
        return;
    }
    // Queue the haptic at the trusted, epoch-checked result boundary. This
    // also works while the screen is off and never waits for D-Bus here.
    if let Some(haptics) = shared.haptics.get() {
        haptics.fingerprint_rejected();
    }
    // Advisory feedback must not end or replace a concurrent PAM conversation.
    shared.push_event(AuthenticationEvent {
        kind: AuthenticationEventKind::FingerprintFeedback,
        state: snapshot_locked(shared, &state, Instant::now()),
        message: message.into(),
    });
}

fn complete_match(shared: &SharedAuthentication, epoch: u64) -> bool {
    let mut state = lock_unpoisoned(&shared.state);
    if state.stopping
        || state.lock_epoch != epoch
        || state.fingerprint_exhausted()
        || !shared.locked.load(Ordering::Acquire)
    {
        return false;
    }
    // Cancel any password prompt and invalidate its eventual result before
    // publishing success. The compositor still owns the input security gate.
    state.generation = state.generation.wrapping_add(1);
    state.lock_epoch = state.lock_epoch.wrapping_add(1);
    state.cancel_requested = state.busy;
    state.prompt = None;
    state.response = None;
    state.failure_count = 0;
    state.cooldown_until = None;
    state.fingerprint_rejections = 0;
    state.fingerprint_unlock = Some(PendingUnlock::Validated);
    shared
        .fingerprint_unlock_pending
        .store(true, Ordering::Release);
    shared.notify();
    denial_platform::loop_wake::wake();
    true
}

pub(super) fn advance_pending_unlock(
    shared: &SharedAuthentication,
    now: Instant,
    outputs_ready: bool,
) -> bool {
    if !shared.fingerprint_unlock_pending.load(Ordering::Acquire) {
        return false;
    }
    let mut state = lock_unpoisoned(&shared.state);
    if state.stopping || !shared.locked.load(Ordering::Acquire) {
        state.fingerprint_unlock = None;
        shared
            .fingerprint_unlock_pending
            .store(false, Ordering::Release);
        return false;
    }
    let Some(pending) = state.fingerprint_unlock else {
        return false;
    };
    if !outputs_ready {
        state.fingerprint_unlock = Some(PendingUnlock::Waking);
        return true;
    }
    match pending {
        PendingUnlock::Waking if !WAKE_SETTLE_DELAY.is_zero() => {
            // Start the delay only after the wake frame reaches the display,
            // not when a DPMS request is merely queued.
            state.fingerprint_unlock = Some(PendingUnlock::Settling(now + WAKE_SETTLE_DELAY));
            return false;
        }
        PendingUnlock::Settling(deadline) if now < deadline => return false,
        PendingUnlock::Validated | PendingUnlock::Waking | PendingUnlock::Settling(_) => {}
    }
    state.fingerprint_unlock = None;
    shared
        .fingerprint_unlock_pending
        .store(false, Ordering::Release);
    shared.locked.store(false, Ordering::Release);
    shared.push_event(AuthenticationEvent {
        kind: AuthenticationEventKind::Result {
            success: true,
            cancelled: false,
        },
        state: snapshot_locked(shared, &state, Instant::now()),
        message: "Fingerprint recognized".into(),
    });
    shared.notify();
    info!("Denial unlocked through fingerprint authentication");
    false
}

#[cfg(test)]
#[path = "fingerprint/tests.rs"]
mod tests;
