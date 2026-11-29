//! Bypass charging: the charger runs the device and the battery keeps its
//! charge, neither charging nor draining.
//!
//! The user turns it on in Settings (`charging.bypass`) and may name apps
//! (`charging.bypassApps`, the app ids their windows carry). With no app the
//! charge is held while the switch is on, and pulling the charger turns the
//! switch off: a bypass switched on for now is not left on by mistake, with
//! the next charger silently not charging. With apps it holds while one of
//! them is on screen, and stays on across chargers.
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

use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction, generic::Generic};
use smithay::reexports::udev;

use super::RuntimeState;

const SUPPLIES: &str = "/sys/class/power_supply";
/// An empty message on it: a power supply changed.
#[cfg(feature = "flutter")]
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
            Ok(PostAction::Continue)
        },
    )?;
    Ok(())
}

/// A charger pulled ends a bypass that holds with no app.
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
#[cfg(feature = "flutter")]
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
    let frontend = state.frontend();
    let settings = frontend.settings.charging();
    let shown =
        settings.bypass && !settings.apps.is_empty() && frontend.charge_hold_app_shown(&settings);
    state.charge_hold.sync(revision, settings.holds(shown));
}

/// What the user chose in Settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ChargingSettings {
    pub(super) bypass: bool,
    /// Window app ids; empty for a bypass that holds whatever is on screen.
    pub(super) apps: Vec<String>,
}

impl ChargingSettings {
    /// Whether the charge is held, given whether one of the apps is on screen.
    pub(super) fn holds(&self, app_shown: bool) -> bool {
        self.bypass && (self.apps.is_empty() || app_shown)
    }

    /// Whether pulling the charger turns the bypass off: on, with no app.
    pub(super) fn ends_with_charger(&self) -> bool {
        self.bypass && self.apps.is_empty()
    }

    /// Whether `app_id`, a window's, is one of the apps.
    pub(super) fn names(&self, app_id: &str) -> bool {
        !app_id.is_empty() && self.apps.iter().any(|app| app.eq_ignore_ascii_case(app_id))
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
    /// Whether a power supply changed since the shell was last told.
    changed: bool,
}

impl Default for ChargeHold {
    fn default() -> Self {
        Self::with_supplies(SUPPLIES)
    }
}

impl ChargeHold {
    fn with_supplies(supplies: impl Into<PathBuf>) -> Self {
        Self {
            supplies: supplies.into(),
            held: None,
            revision: None,
            charger: None,
            changed: false,
        }
    }

    /// Whether the settings changed since the hold last followed them.
    pub(super) fn stale(&self, revision: u64) -> bool {
        self.revision != Some(revision)
    }

    /// Holds the charge or lets it go; writes only when that changes.
    pub(super) fn sync(&mut self, revision: u64, held: bool) {
        self.revision = Some(revision);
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

    /// Follows a power supply event: whether a charger was just pulled.
    pub(super) fn charger_pulled(&mut self) -> bool {
        let attached = charger_attached(&self.supplies);
        let previous = self.charger.replace(attached);
        previous == Some(true) && !attached
    }
}

impl Drop for ChargeHold {
    fn drop(&mut self) {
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
    fn a_bypass_with_apps_holds_while_one_is_shown() {
        let settings = ChargingSettings {
            bypass: true,
            apps: vec!["com.example.Game".to_owned()],
        };
        assert!(settings.holds(true));
        assert!(!settings.holds(false));
        assert!(settings.names("COM.example.game"));
        assert!(!settings.names(""));
        assert!(!settings.ends_with_charger());
        let alone = ChargingSettings {
            bypass: true,
            apps: Vec::new(),
        };
        assert!(alone.holds(false));
        assert!(alone.ends_with_charger());
        assert!(!ChargingSettings::default().holds(true));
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

        let mut hold = ChargeHold::with_supplies(&supplies.0);
        fs::write(&attribute, "auto [inhibit-charge]").unwrap();
        hold.sync(1, false);
        assert_eq!(read(&attribute), "auto", "a hold left behind goes at start");
        assert!(!hold.stale(1));
        assert!(hold.stale(2));
        // The driver lists every behaviour it offers, the chosen one marked.
        fs::write(&attribute, "[auto] inhibit-charge").unwrap();
        hold.sync(2, true);
        assert_eq!(read(&attribute), "inhibit-charge");
        assert_eq!(read(&plain.join("charge_behaviour")), "[auto]");
        fs::write(&attribute, "x").unwrap();
        hold.sync(3, true);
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
}
