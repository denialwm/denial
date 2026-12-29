//! Bypass charging: the charger runs the device and the battery keeps its
//! charge, neither charging nor draining.
//!
//! Settings offers two ways, and either holds the charge:
//!
//! - `charging.bypass` holds it now, and pulling the charger turns it off: a
//!   bypass switched on for now is not left on by mistake, with the next
//!   charger silently not charging.
//! - `charging.bypassForApps` holds it while one of `charging.bypassApps`
//!   (the app ids their windows carry) is on screen, and with
//!   `charging.bypassOtherSessions` while another session has the seat, as a
//!   game started on a display of its own. It stays on across chargers.
//!
//! A game can draw more than the charger gives, and a held battery then
//! drains. Below `charging.bypassFloor` percent it charges, until it is
//! `charging.bypassMargin` points above, and then holds again.
//!
//! Each power supply event also tells the shell, on `denial/power_supply`,
//! to read the battery again: a plug, a pull and a hold show at once rather
//! than at its next look.
//!
//! The battery's driver holds the charge through its `charge_behaviour`, and
//! charges anyway below its own floor. The device's packaging lets Denial
//! write that attribute with a udev rule. Batteries are looked up at each
//! change; without one that offers the hold nothing changes.

use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};

use smithay::reexports::calloop::channel::{self, Sender};
use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction, generic::Generic};
use smithay::reexports::udev;

use super::RuntimeState;

const SUPPLIES: &str = "/sys/class/power_supply";
/// An empty message on it: a power supply changed.
pub(super) const CHANGED_CHANNEL: &std::ffi::CStr = c"denial/power_supply";

/// Follows the power supplies' events, which come with each plug and each
/// change of the battery's level, to see a charger pulled.
pub(super) fn watch(
    handle: &LoopHandle<'_, RuntimeState>,
    charge_hold: &mut ChargeHold,
) -> Result<(), Box<dyn Error>> {
    let (charger_tx, charger_rx) = channel::channel::<bool>();
    handle.insert_source(charger_rx, |event, _, state: &mut RuntimeState| {
        if let channel::Event::Msg(attached) = event {
            charger_changed(state, attached);
        }
    })?;
    charge_hold.set_charger_sender(charger_tx);
    // A charger may be there from the start.
    charge_hold.submit_charger_check();
    let monitor = udev::MonitorBuilder::new()?
        .match_subsystem("power_supply")?
        .listen()?;
    handle.insert_source(
        Generic::new(monitor, Interest::READ, Mode::Level),
        |_, monitor, state: &mut RuntimeState| {
            for _ in monitor.iter() {}
            state.charge_hold.changed = true;
            charger_event(state);
            // The level moved, or a charger came or went: the floor follows,
            // also while another session has the seat and no frame runs.
            follow(state);
            Ok(PostAction::Continue)
        },
    )?;
    Ok(())
}

/// Follows whether a charger is connected.
fn charger_event(state: &mut RuntimeState) {
    if state.charge_hold.offload_writes {
        state.charge_hold.submit_charger_check();
        return;
    }
    let attached = charger_attached(&state.charge_hold.supplies);
    charger_changed(state, attached);
}

/// A charger pulled ends the bypass switched on for now.
fn charger_changed(state: &mut RuntimeState, attached: bool) {
    if state.charge_hold.note_charger(attached) {
        disable_bypass_on_charger_pull(state);
    }
}

fn disable_bypass_on_charger_pull(state: &mut RuntimeState) {
    let settings = &mut state.frontend_mut().settings;
    if !settings.charging().ends_with_charger() {
        return;
    }
    match settings
        .prepare_charging_bypass(settings.revision(), false)
        .and_then(|prepared| settings.commit(prepared))
    {
        Ok(()) => tracing::info!("charger pulled: bypass charging is off"),
        Err(error) => tracing::warn!(%error, "could not turn bypass charging off"),
    }
}

/// Tells the shell a power supply changed, once for the events since the
/// last time.
pub(super) fn publish(
    runtime: &mut super::flutter_runtime::FlutterRuntime,
    state: &mut RuntimeState,
) -> Result<(), Box<dyn Error>> {
    if std::mem::take(&mut state.charge_hold.changed) {
        runtime.publish_power_supply_changed()?;
    }
    Ok(())
}

/// Holds the charge as the settings and the apps on screen ask, when either
/// changed. Each loop turn; reads nothing while they stay as they are.
pub(super) fn synchronize(state: &mut RuntimeState) {
    let revision = state.frontend().settings.revision();
    let windows_changed = state.frontend_mut().take_charge_hold_dirty();
    if !windows_changed && !state.charge_hold.stale(revision) {
        return;
    }
    follow(state);
}

/// Holds the charge as the settings, the apps on screen, the seat and the
/// battery's level ask now: on a power supply event and when the session is
/// paused or comes back.
pub(super) fn follow(state: &mut RuntimeState) {
    let Some(frontend) = state.wayland.as_ref() else {
        return;
    };
    let revision = frontend.settings.revision();
    let settings = frontend.settings.charging();
    let shown =
        settings.for_apps && !settings.apps.is_empty() && frontend.charge_hold_app_shown(&settings);
    let away = !state.lifecycle.seat_active();
    let wanted = settings.wants(shown, away);
    state.charge_hold.sync(revision, wanted, &settings);
}

/// What the user chose in Settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ChargingSettings {
    /// Held now, until the charger is pulled.
    pub(super) bypass: bool,
    /// Held while one of the apps is on screen, or another session has the
    /// seat when `other_sessions`.
    pub(super) for_apps: bool,
    /// Window app ids.
    pub(super) apps: Vec<String>,
    pub(super) other_sessions: bool,
    /// Below it, in percent, a held battery charges.
    pub(super) floor: u8,
    /// How many points above the floor it charges before it holds again.
    pub(super) margin: u8,
}

impl Default for ChargingSettings {
    fn default() -> Self {
        Self {
            bypass: false,
            for_apps: false,
            apps: Vec::new(),
            other_sessions: false,
            floor: DEFAULT_FLOOR,
            margin: DEFAULT_MARGIN,
        }
    }
}

/// The floor and margin Settings starts from: a game drains the battery to
/// 20 %, it charges to 30 % and holds again.
pub(super) const DEFAULT_FLOOR: u8 = 20;
pub(super) const DEFAULT_MARGIN: u8 = 10;

impl ChargingSettings {
    /// Whether the charge is to be held, given whether one of the apps is on
    /// screen and whether another session has the seat.
    pub(super) fn wants(&self, app_shown: bool, session_away: bool) -> bool {
        self.bypass || (self.for_apps && (app_shown || (self.other_sessions && session_away)))
    }

    /// Whether pulling the charger turns the bypass off: switched on for now.
    pub(super) fn ends_with_charger(&self) -> bool {
        self.bypass
    }

    /// Whether `app_id`, a window's, is one of the apps.
    pub(super) fn names(&self, app_id: &str) -> bool {
        !app_id.is_empty() && self.apps.iter().any(|app| app.eq_ignore_ascii_case(app_id))
    }
}

#[derive(Clone, Copy)]
struct SyncRequest {
    wanted: bool,
    floor: u8,
    margin: u8,
}

#[derive(Default)]
struct ChargeHoldWriteState {
    pending_sync: Option<SyncRequest>,
    pending_charger_check: bool,
    force_release: bool,
    closing: bool,
}

/// Lazily-started `SCHED_OTHER` worker that performs all `/sys/class/power_supply`
/// reads and `charge_behaviour` writes off the `SCHED_RR` compositor thread
/// (Qualcomm `qcom-battmgr` sysfs attributes can block for 17-35 ms per read)
/// and flushes synchronously on `Drop` so exit always releases the hold.
struct ChargeHoldWriter {
    shared: Arc<(Mutex<ChargeHoldWriteState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl ChargeHoldWriter {
    fn start(supplies: PathBuf, charger_tx: Option<Sender<bool>>) -> std::io::Result<Self> {
        let shared = Arc::new((Mutex::new(ChargeHoldWriteState::default()), Condvar::new()));
        let worker_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("denial-charge-io".into())
            .spawn(move || {
                crate::cpu_scheduling::normalize_current_worker("charge-io");
                run_charge_hold_writer(supplies, charger_tx, &worker_shared);
            })?;
        Ok(Self {
            shared,
            handle: Some(handle),
        })
    }

    fn submit_sync(&self, request: SyncRequest) {
        let (state, changed) = &*self.shared;
        {
            let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.pending_sync = Some(request);
        }
        changed.notify_all();
    }

    fn submit_charger_check(&self) {
        let (state, changed) = &*self.shared;
        {
            let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.pending_charger_check = true;
        }
        changed.notify_all();
    }

    fn flush_and_stop(&mut self, release_hold: bool) {
        let (state, changed) = &*self.shared;
        {
            let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
            if release_hold {
                guard.force_release = true;
            }
            guard.closing = true;
        }
        changed.notify_all();
        if let Some(handle) = self.handle.take()
            && handle.join().is_err()
        {
            tracing::warn!("charge hold sysfs worker panicked during shutdown");
        }
    }
}

impl Drop for ChargeHoldWriter {
    fn drop(&mut self) {
        self.flush_and_stop(false);
    }
}

fn run_charge_hold_writer(
    supplies: PathBuf,
    charger_tx: Option<Sender<bool>>,
    shared: &(Mutex<ChargeHoldWriteState>, Condvar),
) {
    let (state, changed) = shared;
    let mut held: Option<bool> = None;
    let mut recharging = false;
    let mut charger: Option<bool> = None;
    let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let check_charger = std::mem::take(&mut guard.pending_charger_check);
        let sync_req = guard.pending_sync.take();
        let force_release = std::mem::take(&mut guard.force_release);
        if !check_charger && sync_req.is_none() && !force_release {
            if guard.closing {
                return;
            }
            guard = changed.wait(guard).unwrap_or_else(PoisonError::into_inner);
            continue;
        }
        drop(guard);
        if check_charger {
            let attached = charger_attached(&supplies);
            if charger.replace(attached) != Some(attached)
                && let Some(tx) = &charger_tx
            {
                let _ = tx.send(attached);
            }
        }
        if let Some(req) = sync_req {
            let next_held = if req.wanted {
                let current_level = level(&supplies);
                let next_recharging = match current_level {
                    Some(lvl) if lvl < u32::from(req.floor) => true,
                    Some(lvl) if lvl >= u32::from(req.floor) + u32::from(req.margin) => false,
                    _ => recharging,
                };
                if next_recharging != recharging {
                    recharging = next_recharging;
                    tracing::info!(
                        level = ?current_level,
                        floor = req.floor,
                        recharging,
                        "bypass charging follows the floor"
                    );
                }
                !recharging
            } else {
                recharging = false;
                false
            };
            if held != Some(next_held) {
                held = Some(next_held);
                for attribute in batteries(&supplies) {
                    write(&attribute, next_held);
                }
            }
        }
        if force_release && held == Some(true) {
            held = Some(false);
            for attribute in batteries(&supplies) {
                write(&attribute, false);
            }
        }
        guard = state.lock().unwrap_or_else(PoisonError::into_inner);
    }
}

pub(super) struct ChargeHold {
    supplies: PathBuf,
    /// What Denial last asked of the batteries (synchronous test path).
    held: Option<bool>,
    /// The settings revision `held` follows.
    revision: Option<u64>,
    /// Whether a charger was attached at the last power supply event.
    charger: Option<bool>,
    /// The battery fell below the floor and has not yet charged the margin
    /// above it: a wanted hold charges (sync path).
    recharging: bool,
    /// Whether a power supply changed since the shell was last told.
    pub(super) changed: bool,
    /// Whether sysfs reads and writes are offloaded to a background worker
    /// (true in production, false in synchronous unit tests).
    offload_writes: bool,
    charger_tx: Option<Sender<bool>>,
    writer: Option<ChargeHoldWriter>,
}

impl Default for ChargeHold {
    fn default() -> Self {
        let mut hold = Self::with_supplies(SUPPLIES);
        hold.offload_writes = true;
        hold
    }
}

impl ChargeHold {
    fn with_supplies(supplies: impl Into<PathBuf>) -> Self {
        Self {
            supplies: supplies.into(),
            held: None,
            revision: None,
            charger: None,
            recharging: false,
            changed: false,
            offload_writes: false,
            charger_tx: None,
            writer: None,
        }
    }

    /// Where the worker says that a charger came or went.
    fn set_charger_sender(&mut self, tx: Sender<bool>) {
        self.charger_tx = Some(tx);
    }

    /// Whether a charger is connected, with a cable or without.
    pub(super) fn charger_connected(&self) -> bool {
        self.charger == Some(true)
    }

    fn ensure_writer(&mut self) -> Option<&ChargeHoldWriter> {
        if self.writer.is_none() {
            match ChargeHoldWriter::start(self.supplies.clone(), self.charger_tx.clone()) {
                Ok(writer) => self.writer = Some(writer),
                Err(error) => {
                    tracing::warn!(%error, "could not start charge hold writer; falling back to sync");
                }
            }
        }
        self.writer.as_ref()
    }

    /// Checks charger attachment off the compositor thread when offloading is enabled.
    pub(super) fn submit_charger_check(&mut self) {
        if let Some(writer) = self.ensure_writer() {
            writer.submit_charger_check();
        }
    }

    /// Whether the settings changed since the hold last followed them.
    pub(super) fn stale(&self, revision: u64) -> bool {
        self.revision != Some(revision)
    }

    /// Holds the charge when `wanted` and the battery is above the floor, or
    /// lets it go; writes only when that changes.
    pub(super) fn sync(&mut self, revision: u64, wanted: bool, settings: &ChargingSettings) {
        self.revision = Some(revision);
        if self.offload_writes {
            let req = SyncRequest {
                wanted,
                floor: settings.floor,
                margin: settings.margin,
            };
            if let Some(writer) = self.ensure_writer() {
                writer.submit_sync(req);
                return;
            }
        }
        let held = if wanted {
            let level = level(&self.supplies);
            let recharging = match level {
                Some(level) if level < u32::from(settings.floor) => true,
                Some(level) if level >= u32::from(settings.floor) + u32::from(settings.margin) => {
                    false
                }
                _ => self.recharging,
            };
            if recharging != self.recharging {
                self.recharging = recharging;
                tracing::info!(
                    level = ?level,
                    floor = settings.floor,
                    recharging,
                    "bypass charging follows the floor"
                );
            }
            !recharging
        } else {
            self.recharging = false;
            false
        };
        // At start too: a Denial that stopped without letting go left the
        // hold on.
        if self.held == Some(held) {
            return;
        }
        self.held = Some(held);
        for attribute in batteries(&self.supplies) {
            write(&attribute, held);
        }
    }

    /// Notes whether a charger is attached. Returns whether it was just
    /// pulled.
    fn note_charger(&mut self, attached: bool) -> bool {
        self.charger.replace(attached) == Some(true) && !attached
    }
}

impl Drop for ChargeHold {
    fn drop(&mut self) {
        if let Some(mut writer) = self.writer.take() {
            writer.flush_and_stop(true);
            return;
        }
        if self.held == Some(true) {
            for attribute in batteries(&self.supplies) {
                write(&attribute, false);
            }
        }
    }
}

/// The `charge_behaviour` of each battery that offers the hold.
fn batteries(supplies: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(supplies) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| read(&entry.path().join("type")) == "Battery")
        .map(|entry| entry.path().join("charge_behaviour"))
        .filter(|attribute| {
            read(attribute)
                .split_whitespace()
                .any(|behaviour| behaviour.trim_matches(['[', ']']) == "inhibit-charge")
        })
        .collect()
}

/// The lowest charge level, in percent, of the batteries that offer the hold.
fn level(supplies: &Path) -> Option<u32> {
    batteries(supplies)
        .iter()
        .filter_map(|attribute| read(&attribute.with_file_name("capacity")).parse().ok())
        .min()
}

/// Whether any supply that is not a battery is online: 1 at a fixed voltage,
/// 2 at one the phone sets (USB PPS).
fn charger_attached(supplies: &Path) -> bool {
    let Ok(entries) = fs::read_dir(supplies) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        read(&path.join("type")) != "Battery"
            && matches!(read(&path.join("online")).as_str(), "1" | "2")
    })
}

fn read(path: &Path) -> String {
    fs::read_to_string(path)
        .map(|text| text.trim().to_owned())
        .unwrap_or_default()
}

fn write(attribute: &Path, held: bool) {
    let value: &[u8] = if held { b"inhibit-charge" } else { b"auto" };
    let result = OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(attribute)
        .and_then(|mut file| file.write_all(value));
    match result {
        Ok(()) => tracing::info!(attribute = %attribute.display(), held, "bypass charging"),
        Err(error) => tracing::warn!(
            %error,
            attribute = %attribute.display(),
            "could not change bypass charging"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Supplies(PathBuf);

    impl Supplies {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("denial-charge-hold-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn supply(&self, name: &str, files: &[(&str, &str)]) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(&path).unwrap();
            for (file, text) in files {
                fs::write(path.join(file), text).unwrap();
            }
            path
        }
    }

    impl Drop for Supplies {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_switch_and_the_app_rule_each_hold() {
        let apps = ChargingSettings {
            for_apps: true,
            apps: vec!["com.example.Game".to_owned()],
            ..ChargingSettings::default()
        };
        assert!(apps.wants(true, false));
        assert!(!apps.wants(false, false));
        assert!(
            !apps.wants(false, true),
            "another session counts only when asked"
        );
        assert!(apps.names("COM.example.game"));
        assert!(!apps.names(""));
        assert!(!apps.ends_with_charger());
        let sessions = ChargingSettings {
            other_sessions: true,
            ..apps.clone()
        };
        assert!(sessions.wants(false, true));
        let disarmed = ChargingSettings {
            for_apps: false,
            ..sessions.clone()
        };
        assert!(!disarmed.wants(true, true));
        let forced = ChargingSettings {
            bypass: true,
            ..disarmed
        };
        assert!(forced.wants(false, false));
        assert!(forced.ends_with_charger());
        assert!(!ChargingSettings::default().wants(true, true));
    }

    #[test]
    fn under_the_floor_a_held_battery_charges_up_the_margin() {
        let supplies = Supplies::new("floor");
        let battery = supplies.supply(
            "bat",
            &[
                ("type", "Battery\n"),
                ("charge_behaviour", "[auto] inhibit-charge\n"),
                ("capacity", "40\n"),
            ],
        );
        let attribute = battery.join("charge_behaviour");
        let capacity = battery.join("capacity");
        let settings = ChargingSettings {
            bypass: true,
            ..ChargingSettings::default()
        };
        // What Denial wrote, the attribute then listing every behaviour as
        // the driver does.
        let written = || {
            let value = read(&attribute);
            let listed = if value == "auto" {
                "[auto] inhibit-charge"
            } else {
                "auto [inhibit-charge]"
            };
            fs::write(&attribute, listed).unwrap();
            value
        };
        let mut hold = ChargeHold::with_supplies(&supplies.0);
        hold.sync(1, true, &settings);
        assert_eq!(written(), "inhibit-charge");
        fs::write(&capacity, "19\n").unwrap();
        hold.sync(1, true, &settings);
        assert_eq!(written(), "auto", "under 20 % it charges");
        fs::write(&capacity, "25\n").unwrap();
        hold.sync(1, true, &settings);
        assert_eq!(
            read(&attribute),
            "[auto] inhibit-charge",
            "and goes on up to 30 %"
        );
        fs::write(&capacity, "30\n").unwrap();
        hold.sync(1, true, &settings);
        assert_eq!(written(), "inhibit-charge");
        fs::write(&capacity, "25\n").unwrap();
        hold.sync(1, true, &settings);
        assert_eq!(
            read(&attribute),
            "auto [inhibit-charge]",
            "above the floor it holds"
        );
    }

    #[test]
    fn the_hold_writes_batteries_that_offer_it_and_only_on_change() {
        let supplies = Supplies::new("write");
        let battery = supplies.supply(
            "bat",
            &[
                ("type", "Battery\n"),
                ("charge_behaviour", "[auto] inhibit-charge\n"),
            ],
        );
        let plain = supplies.supply(
            "plain",
            &[("type", "Battery\n"), ("charge_behaviour", "[auto]\n")],
        );
        let attribute = battery.join("charge_behaviour");

        let settings = ChargingSettings::default();
        let mut hold = ChargeHold::with_supplies(&supplies.0);
        fs::write(&attribute, "auto [inhibit-charge]").unwrap();
        hold.sync(1, false, &settings);
        assert_eq!(read(&attribute), "auto", "a hold left behind goes at start");
        assert!(!hold.stale(1));
        assert!(hold.stale(2));
        // The driver lists every behaviour it offers, the chosen one marked.
        fs::write(&attribute, "[auto] inhibit-charge").unwrap();
        hold.sync(2, true, &settings);
        assert_eq!(read(&attribute), "inhibit-charge");
        assert_eq!(read(&plain.join("charge_behaviour")), "[auto]");
        fs::write(&attribute, "x").unwrap();
        hold.sync(3, true, &settings);
        assert_eq!(read(&attribute), "x", "an unchanged hold writes nothing");
        fs::write(&attribute, "auto [inhibit-charge]").unwrap();
        drop(hold);
        assert_eq!(read(&attribute), "auto", "exit lets the charge go");
    }

    #[test]
    fn pulling_the_charger_is_seen_once() {
        let supplies = Supplies::new("charger");
        let usb = supplies.supply("usb", &[("type", "USB\n"), ("online", "1\n")]);
        supplies.supply("bat", &[("type", "Battery\n"), ("online", "1\n")]);

        let mut hold = ChargeHold::with_supplies(&supplies.0);
        assert!(!hold.charger_connected());
        let look = |hold: &mut ChargeHold| hold.note_charger(charger_attached(&supplies.0));
        assert!(!look(&mut hold), "the first look only learns the state");
        assert!(hold.charger_connected());
        fs::write(usb.join("online"), "0\n").unwrap();
        assert!(look(&mut hold));
        assert!(!hold.charger_connected());
        assert!(!look(&mut hold));
        for online in ["1\n", "2\n"] {
            fs::write(usb.join("online"), online).unwrap();
            assert!(!look(&mut hold));
            assert!(hold.charger_connected());
        }
    }

    #[test]
    fn offloaded_charge_hold_writes_in_background_and_releases_on_drop() {
        let supplies = Supplies::new("offload");
        let battery = supplies.supply(
            "bat",
            &[
                ("type", "Battery\n"),
                ("charge_behaviour", "[auto] inhibit-charge\n"),
                ("capacity", "50\n"),
            ],
        );
        let attribute = battery.join("charge_behaviour");
        let settings = ChargingSettings {
            bypass: true,
            ..ChargingSettings::default()
        };
        let mut hold = ChargeHold::with_supplies(&supplies.0);
        hold.offload_writes = true;
        hold.sync(1, true, &settings);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while read(&attribute) != "inhibit-charge" && std::time::Instant::now() < deadline {
            thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(read(&attribute), "inhibit-charge");
        // Restore driver format so Drop sees inhibit-charge as supported.
        fs::write(&attribute, "auto [inhibit-charge]\n").unwrap();
        drop(hold);
        assert_eq!(read(&attribute), "auto");
    }

    #[test]
    fn the_worker_tells_of_each_charger_change_once() {
        let supplies = Supplies::new("offload-pull");
        let usb = supplies.supply("usb", &[("type", "USB\n"), ("online", "1\n")]);
        let battery = supplies.supply(
            "bat",
            &[
                ("type", "Battery\n"),
                ("charge_behaviour", "[auto] inhibit-charge\n"),
                ("capacity", "50\n"),
            ],
        );
        let attribute = battery.join("charge_behaviour");
        let settings = ChargingSettings {
            bypass: true,
            ..ChargingSettings::default()
        };

        let mut event_loop: smithay::reexports::calloop::EventLoop<Vec<bool>> =
            smithay::reexports::calloop::EventLoop::try_new().unwrap();
        let (tx, rx) = channel::channel::<bool>();
        event_loop
            .handle()
            .insert_source(rx, |event, _, seen: &mut Vec<bool>| {
                if let channel::Event::Msg(attached) = event {
                    seen.push(attached);
                }
            })
            .unwrap();

        let mut hold = ChargeHold::with_supplies(&supplies.0);
        hold.offload_writes = true;
        hold.set_charger_sender(tx);

        // First look learns online=1; pairing with sync gives a deterministic
        // barrier since the worker processes check_charger before sync.
        hold.submit_charger_check();
        hold.sync(1, true, &settings);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while read(&attribute) != "inhibit-charge" && std::time::Instant::now() < deadline {
            thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(read(&attribute), "inhibit-charge");

        let mut seen = Vec::new();
        event_loop
            .dispatch(Some(std::time::Duration::ZERO), &mut seen)
            .unwrap();
        assert_eq!(seen, [true], "the first look tells what is attached");

        fs::write(usb.join("online"), "0\n").unwrap();
        hold.submit_charger_check();
        let pull_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while seen.len() < 2 && std::time::Instant::now() < pull_deadline {
            event_loop
                .dispatch(Some(std::time::Duration::from_millis(20)), &mut seen)
                .unwrap();
        }
        assert_eq!(seen, [true, false], "unplugging notifies channel");

        // Second check while still unplugged must not re-fire.
        fs::write(&attribute, "auto [inhibit-charge]\n").unwrap();
        hold.submit_charger_check();
        hold.sync(2, false, &settings);
        let release_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while read(&attribute) != "auto" && std::time::Instant::now() < release_deadline {
            thread::sleep(std::time::Duration::from_millis(5));
        }
        event_loop
            .dispatch(Some(std::time::Duration::ZERO), &mut seen)
            .unwrap();
        assert_eq!(seen, [true, false], "staying unplugged fires only once");
    }
}
