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

use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction, generic::Generic};
use smithay::reexports::udev;

use super::RuntimeState;

const SUPPLIES: &str = "/sys/class/power_supply";
/// An empty message on it: a power supply changed.
pub(super) const CHANGED_CHANNEL: &std::ffi::CStr = c"denial/power_supply";

/// Follows the power supplies' events, which come with each plug and each
/// change of the battery's level, to see a charger pulled.
pub(super) fn watch(handle: &LoopHandle<'_, RuntimeState>) -> Result<(), Box<dyn Error>> {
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

/// A charger pulled ends the bypass switched on for now.
fn charger_event(state: &mut RuntimeState) {
    if !state.charge_hold.charger_pulled() {
        return;
    }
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

#[derive(Default)]
struct ChargeHoldWriteState {
    pending: Option<bool>,
    closing: bool,
}

/// Lazily-started `SCHED_OTHER` worker that writes `charge_behaviour` sysfs
/// attributes off the `SCHED_RR` compositor thread and flushes synchronously
/// on `Drop` so exit always releases the hold.
struct ChargeHoldWriter {
    shared: Arc<(Mutex<ChargeHoldWriteState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl ChargeHoldWriter {
    fn start(supplies: PathBuf) -> std::io::Result<Self> {
        let shared = Arc::new((Mutex::new(ChargeHoldWriteState::default()), Condvar::new()));
        let worker_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("denial-charge-io".into())
            .spawn(move || {
                crate::cpu_scheduling::normalize_current_worker("charge-io");
                run_charge_hold_writer(supplies, &worker_shared);
            })?;
        Ok(Self {
            shared,
            handle: Some(handle),
        })
    }

    fn submit(&self, held: bool) {
        let (state, changed) = &*self.shared;
        {
            let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.pending = Some(held);
        }
        changed.notify_all();
    }

    fn flush_and_stop(&mut self, final_hold: Option<bool>) {
        let (state, changed) = &*self.shared;
        {
            let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(held) = final_hold {
                guard.pending = Some(held);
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
        self.flush_and_stop(None);
    }
}

fn run_charge_hold_writer(supplies: PathBuf, shared: &(Mutex<ChargeHoldWriteState>, Condvar)) {
    let (state, changed) = shared;
    let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let Some(held) = guard.pending.take() else {
            if guard.closing {
                return;
            }
            guard = changed.wait(guard).unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        drop(guard);
        for attribute in batteries(&supplies) {
            write(&attribute, held);
        }
        guard = state.lock().unwrap_or_else(PoisonError::into_inner);
    }
}

pub(super) struct ChargeHold {
    supplies: PathBuf,
    /// What Denial last asked of the batteries.
    held: Option<bool>,
    /// The settings revision `held` follows.
    revision: Option<u64>,
    /// Whether a charger was attached at the last power supply event.
    charger: Option<bool>,
    /// The battery fell below the floor and has not yet charged the margin
    /// above it: a wanted hold charges.
    recharging: bool,
    /// Whether a power supply changed since the shell was last told.
    pub(super) changed: bool,
    /// Whether sysfs writes are offloaded to a background worker (true in
    /// production, false in synchronous unit tests).
    offload_writes: bool,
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
            writer: None,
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
        if self.offload_writes {
            if self.writer.is_none() {
                match ChargeHoldWriter::start(self.supplies.clone()) {
                    Ok(writer) => self.writer = Some(writer),
                    Err(error) => {
                        tracing::warn!(%error, "could not start charge hold writer; writing synchronously");
                    }
                }
            }
            if let Some(writer) = &self.writer {
                writer.submit(held);
                return;
            }
        }
        for attribute in batteries(&self.supplies) {
            write(&attribute, held);
        }
    }

    /// Follows a power supply event: whether a charger was just pulled.
    pub(super) fn charger_pulled(&mut self) -> bool {
        let attached = charger_attached(&self.supplies);
        let previous = self.charger.replace(attached);
        previous == Some(true) && !attached
    }
}

impl Drop for ChargeHold {
    fn drop(&mut self) {
        let release = (self.held == Some(true)).then_some(false);
        if let Some(mut writer) = self.writer.take() {
            writer.flush_and_stop(release);
            return;
        }
        if release.is_some() {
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

/// Whether any supply that is not a battery is online.
fn charger_attached(supplies: &Path) -> bool {
    let Ok(entries) = fs::read_dir(supplies) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        read(&path.join("type")) != "Battery" && read(&path.join("online")) == "1"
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
        assert!(
            !hold.charger_pulled(),
            "the first look only learns the state"
        );
        fs::write(usb.join("online"), "0\n").unwrap();
        assert!(hold.charger_pulled());
        assert!(!hold.charger_pulled());
        fs::write(usb.join("online"), "1\n").unwrap();
        assert!(!hold.charger_pulled());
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
}
