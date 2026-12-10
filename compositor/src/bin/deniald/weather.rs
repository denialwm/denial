//! Session D-Bus weather consumer (`org.denialwm.Weather1`).
//!
//! Runs as a single async task on the shared `denial-services` executor using
//! `deniald`'s session bus connection. When weather is off (or manual without
//! both country and city), it never activates `org.denialwm.Weather` and stays
//! idle. When enabled, it tracks `NameOwnerChanged` and `PropertiesChanged`,
//! forwards `Configure(a{sv})` to the active provider, validates readings, and
//! publishes compact JSON snapshots to Flutter on `denial/weather_state`.

use std::collections::HashMap;
use std::error::Error;
use std::ffi::CStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_channel::{Receiver, Sender};
use futures_lite::{FutureExt, StreamExt};
use serde::Serialize;
use tracing::debug;
use zbus::fdo::DBusProxy;
use zbus::zvariant::{OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream};

pub(super) const STATE_CHANNEL: &CStr = c"denial/weather_state";

const SERVICE_NAME: &str = "org.denialwm.Weather";
const OBJECT_PATH: &str = "/org/denialwm/Weather";
const INTERFACE_NAME: &str = "org.denialwm.Weather1";

const MAX_LOCATION_BYTES: usize = 64;
const MAX_PROVIDER_NAME_BYTES: usize = 64;
const MAX_AGE_SECS: i64 = 6 * 60 * 60;
const RECONNECT_DELAY: Duration = Duration::from_secs(5);
const SETTLE_DELAY: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum WeatherMode {
    #[default]
    Off,
    Auto,
    Manual,
}

impl WeatherMode {
    pub(super) fn parse(value: &str) -> Self {
        match value {
            "auto" => Self::Auto,
            "manual" => Self::Manual,
            _ => Self::Off,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::Manual => "manual",
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct WeatherSettings {
    pub(super) mode: WeatherMode,
    pub(super) country: String,
    pub(super) city: String,
}

impl WeatherSettings {
    pub(super) fn is_active(&self) -> bool {
        match self.mode {
            WeatherMode::Off => false,
            WeatherMode::Auto => true,
            WeatherMode::Manual => !self.country.is_empty() && !self.city.is_empty(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct WeatherSnapshot {
    pub(super) available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) temperature_c: Option<f64>,
    pub(super) condition: String,
    pub(super) is_day: bool,
    pub(super) location: String,
    pub(super) updated_at: i64,
    pub(super) provider_name: String,
}

impl Default for WeatherSnapshot {
    fn default() -> Self {
        Self::unavailable()
    }
}

impl WeatherSnapshot {
    pub(super) fn unavailable() -> Self {
        Self {
            available: false,
            temperature_c: None,
            condition: "unknown".to_owned(),
            is_day: true,
            location: String::new(),
            updated_at: 0,
            provider_name: String::new(),
        }
    }
}

struct SharedState {
    snapshot: Mutex<(u64, WeatherSnapshot)>,
    dirty: AtomicBool,
}

impl SharedState {
    fn new() -> Self {
        Self {
            // Revision starts at 1 so a newly attached Flutter runtime always
            // receives the initial snapshot.
            snapshot: Mutex::new((1, WeatherSnapshot::unavailable())),
            dirty: AtomicBool::new(true),
        }
    }

    fn update(&self, next: WeatherSnapshot) {
        let mut guard = self.snapshot.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.1 == next {
            return;
        }
        guard.0 = guard.0.saturating_add(1).max(1);
        guard.1 = next;
        self.dirty.store(true, Ordering::Release);
        crate::loop_wake::wake();
    }

    fn current(&self) -> (u64, WeatherSnapshot) {
        let guard = self.snapshot.lock().unwrap_or_else(PoisonError::into_inner);
        (guard.0, guard.1.clone())
    }
}

pub(super) struct Weather {
    shared: Arc<SharedState>,
    commands: Option<Sender<WeatherSettings>>,
    _task: Option<denial_platform::services::Task<()>>,
    last_settings_revision: u64,
    last_settings: WeatherSettings,
}

impl Default for Weather {
    fn default() -> Self {
        Self {
            shared: Arc::new(SharedState::new()),
            commands: None,
            _task: None,
            last_settings_revision: 0,
            last_settings: WeatherSettings::default(),
        }
    }
}

impl Weather {
    pub(super) fn start(&mut self, initial: WeatherSettings) {
        if self.commands.is_some() {
            return;
        }
        let (tx, rx) = async_channel::bounded(8);
        self.last_settings = initial.clone();
        let _ = tx.try_send(initial);
        let shared = Arc::clone(&self.shared);
        match denial_platform::services::spawn(run_worker(rx, shared)) {
            Ok(task) => {
                self.commands = Some(tx);
                self._task = Some(task);
            }
            Err(error) => {
                debug!(%error, "could not start weather D-Bus monitor");
            }
        }
    }

    pub(super) fn has_pending_update(&self) -> bool {
        self.shared.dirty.load(Ordering::Acquire)
    }

    pub(super) fn stale(&self, settings_revision: u64) -> bool {
        settings_revision != self.last_settings_revision
    }

    pub(super) fn synchronize_settings(&mut self, revision: u64, current: WeatherSettings) {
        self.last_settings_revision = revision;
        if current == self.last_settings {
            return;
        }
        self.last_settings = current.clone();
        if let Some(tx) = &self.commands {
            let _ = tx.try_send(current);
        }
    }

    pub(super) fn publish(
        &self,
        runtime: &mut crate::flutter_runtime::FlutterRuntime,
    ) -> Result<(), Box<dyn Error>> {
        let (revision, snapshot) = self.shared.current();
        self.shared.dirty.store(false, Ordering::Release);
        runtime.publish_weather(revision, &snapshot)
    }
}

async fn run_worker(rx: Receiver<WeatherSettings>, shared: Arc<SharedState>) {
    let mut config = match rx.recv().await {
        Ok(initial) => initial,
        Err(_) => return,
    };

    loop {
        if !config.is_active() {
            shared.update(WeatherSnapshot::unavailable());
            notify_provider_off_if_running().await;
            match rx.recv().await {
                Ok(next) => {
                    config = next;
                    continue;
                }
                Err(_) => return,
            }
        }

        match follow_bus(&rx, &mut config, &shared).await {
            BusExit::Closed => return,
            BusExit::ConfigChanged => continue,
            BusExit::Disconnected(error) => {
                debug!(%error, "session bus unavailable to weather monitor");
                shared.update(WeatherSnapshot::unavailable());
                let next = async { rx.recv().await.ok().map(Some) }
                    .or(async {
                        async_io::Timer::after(RECONNECT_DELAY).await;
                        Some(None)
                    })
                    .await;
                match next {
                    None => return,
                    Some(Some(updated)) => config = updated,
                    Some(None) => {}
                }
            }
        }
    }
}

enum BusExit {
    Closed,
    ConfigChanged,
    Disconnected(String),
}

async fn notify_provider_off_if_running() {
    let Ok(bus) = crate::bus::session().await else {
        return;
    };
    let Ok(dbus) = DBusProxy::new(&bus).await else {
        return;
    };
    let Ok(name) = zbus::names::BusName::try_from(SERVICE_NAME) else {
        return;
    };
    if dbus.name_has_owner(name).await.unwrap_or(false) {
        let off = WeatherSettings::default();
        let _ = send_configure(&bus, &off).await;
    }
}

async fn follow_bus(
    rx: &Receiver<WeatherSettings>,
    config: &mut WeatherSettings,
    shared: &Arc<SharedState>,
) -> BusExit {
    let bus = match crate::bus::session().await {
        Ok(bus) => bus,
        Err(error) => return BusExit::Disconnected(error.to_string()),
    };
    let dbus = match DBusProxy::new(&bus).await {
        Ok(dbus) => dbus,
        Err(error) => return BusExit::Disconnected(error.to_string()),
    };
    let mut owners = match dbus
        .receive_name_owner_changed_with_args(&[(0, SERVICE_NAME)])
        .await
    {
        Ok(stream) => stream,
        Err(error) => return BusExit::Disconnected(error.to_string()),
    };
    let rule = match MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(SERVICE_NAME)
        .and_then(|builder| builder.path(OBJECT_PATH))
        .and_then(|builder| builder.interface("org.freedesktop.DBus.Properties"))
        .and_then(|builder| builder.member("PropertiesChanged"))
        .and_then(|builder| builder.arg(0, INTERFACE_NAME))
    {
        Ok(builder) => builder.build(),
        Err(error) => return BusExit::Disconnected(error.to_string()),
    };
    let mut signals = match MessageStream::for_match_rule(rule, &bus, Some(32)).await {
        Ok(stream) => stream,
        Err(error) => return BusExit::Disconnected(error.to_string()),
    };

    loop {
        if !config.is_active() {
            return BusExit::ConfigChanged;
        }
        // Attempt Configure first: if a D-Bus-activatable provider is installed
        // (such as weatherd or a custom ~/.local/share/dbus-1/services entry),
        // this activates it on demand. Providers that omit Configure return
        // UnknownMethod, which is allowed.
        let configure_result = send_configure(&bus, config).await;
        let snapshot = match read_snapshot(&bus).await {
            Ok(snapshot) => Some(snapshot),
            Err(error) => {
                debug!(
                    %error,
                    configure = ?configure_result.err(),
                    "weather provider unavailable; waiting for owner"
                );
                None
            }
        };

        let Some(initial) = snapshot else {
            shared.update(WeatherSnapshot::unavailable());
            // Wait passively for either a provider to appear on the session bus
            // or for the user to change weather settings.
            loop {
                enum IdleWake {
                    Config(Option<WeatherSettings>),
                    Owner(Option<bool>),
                }
                let wake = async { IdleWake::Config(rx.recv().await.ok()) }
                    .or(async {
                        let appeared = owners.next().await.map(|signal| {
                            signal
                                .args()
                                .is_ok_and(|args| args.new_owner().is_some())
                        });
                        IdleWake::Owner(appeared)
                    })
                    .await;
                match wake {
                    IdleWake::Config(None) => return BusExit::Closed,
                    IdleWake::Config(Some(next)) => {
                        *config = next;
                        return BusExit::ConfigChanged;
                    }
                    IdleWake::Owner(None) => {
                        return BusExit::Disconnected("session bus closed".to_owned());
                    }
                    IdleWake::Owner(Some(true)) => break,
                    IdleWake::Owner(Some(false)) => {}
                }
            }
            continue;
        };

        shared.update(initial);

        // Connected to an active provider: react to PropertiesChanged,
        // NameOwnerChanged, or settings updates.
        loop {
            enum ActiveWake {
                Config(Option<WeatherSettings>),
                Changed(bool),
                Owner(Option<bool>),
            }
            let wake = async { ActiveWake::Config(rx.recv().await.ok()) }
                .or(async { ActiveWake::Changed(signals.next().await.is_some()) })
                .or(async {
                    let appeared = owners.next().await.map(|signal| {
                        signal
                            .args()
                            .is_ok_and(|args| args.new_owner().is_some())
                    });
                    ActiveWake::Owner(appeared)
                })
                .await;

            match wake {
                ActiveWake::Config(None) => return BusExit::Closed,
                ActiveWake::Config(Some(next)) => {
                    *config = next;
                    if !config.is_active() {
                        return BusExit::ConfigChanged;
                    }
                    let _ = send_configure(&bus, config).await;
                    if let Ok(snapshot) = read_snapshot(&bus).await {
                        shared.update(snapshot);
                    }
                }
                ActiveWake::Changed(false) => {
                    return BusExit::Disconnected("weather signal stream ended".to_owned());
                }
                ActiveWake::Changed(true) => {
                    async_io::Timer::after(SETTLE_DELAY).await;
                    while futures_lite::future::poll_once(signals.next())
                        .await
                        .is_some()
                    {}
                    match read_snapshot(&bus).await {
                        Ok(snapshot) => shared.update(snapshot),
                        Err(_) => break,
                    }
                }
                ActiveWake::Owner(None) => {
                    return BusExit::Disconnected("session bus closed".to_owned());
                }
                ActiveWake::Owner(Some(false)) => {
                    shared.update(WeatherSnapshot::unavailable());
                    break;
                }
                ActiveWake::Owner(Some(true)) => {
                    // A new provider took over org.denialwm.Weather: push
                    // configuration and read its current snapshot.
                    break;
                }
            }
        }
    }
}

async fn send_configure(bus: &Connection, config: &WeatherSettings) -> zbus::Result<()> {
    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("mode", Value::from(config.mode.as_str()));
    options.insert("country", Value::from(config.country.as_str()));
    options.insert("city", Value::from(config.city.as_str()));
    bus.call_method(
        Some(SERVICE_NAME),
        OBJECT_PATH,
        Some(INTERFACE_NAME),
        "Configure",
        &(options,),
    )
    .await
    .map(drop)
}

async fn read_snapshot(bus: &Connection) -> zbus::Result<WeatherSnapshot> {
    let reply = bus
        .call_method(
            Some(SERVICE_NAME),
            OBJECT_PATH,
            Some("org.freedesktop.DBus.Properties"),
            "GetAll",
            &(INTERFACE_NAME,),
        )
        .await?;
    let props: HashMap<String, OwnedValue> = reply.body().deserialize()?;
    Ok(parse_properties(&props, unix_now()))
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

fn normalize_condition(raw: &str) -> &'static str {
    match raw.trim() {
        "clear" => "clear",
        "partly-cloudy" => "partly-cloudy",
        "cloudy" => "cloudy",
        "fog" => "fog",
        "drizzle" => "drizzle",
        "rain" => "rain",
        "snow" => "snow",
        "storm" => "storm",
        _ => "unknown",
    }
}

fn sanitize_text(raw: &str, max_bytes: usize) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|ch| !ch.is_control())
        .collect();
    if cleaned.len() <= max_bytes {
        return cleaned;
    }
    let mut end = max_bytes;
    while end > 0 && !cleaned.is_char_boundary(end) {
        end -= 1;
    }
    cleaned[..end].trim_end().to_owned()
}

fn prop<T: TryFrom<OwnedValue>>(props: &HashMap<String, OwnedValue>, name: &str) -> Option<T> {
    props
        .get(name)
        .and_then(|value| value.try_clone().ok()?.try_into().ok())
}

fn parse_properties(props: &HashMap<String, OwnedValue>, now: i64) -> WeatherSnapshot {
    let provider_name = sanitize_text(
        &prop::<String>(props, "ProviderName").unwrap_or_default(),
        MAX_PROVIDER_NAME_BYTES,
    );
    let available = prop::<bool>(props, "Available").unwrap_or(false);
    let temperature_c = prop::<f64>(props, "TemperatureC")
        .filter(|value| value.is_finite() && (-100.0..=100.0).contains(value));
    let updated_at = prop::<i64>(props, "UpdatedAt").unwrap_or(0);
    let stale = updated_at > 0 && now > updated_at && now - updated_at > MAX_AGE_SECS;

    if !available || temperature_c.is_none() || stale {
        return WeatherSnapshot {
            provider_name,
            ..WeatherSnapshot::unavailable()
        };
    }

    let condition = normalize_condition(&prop::<String>(props, "Condition").unwrap_or_default());
    let is_day = prop::<bool>(props, "IsDay").unwrap_or(true);
    let location = sanitize_text(
        &prop::<String>(props, "Location").unwrap_or_default(),
        MAX_LOCATION_BYTES,
    );

    WeatherSnapshot {
        available: true,
        temperature_c,
        condition: condition.to_owned(),
        is_day,
        location,
        updated_at,
        provider_name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(value: impl Into<Value<'static>>) -> OwnedValue {
        OwnedValue::try_from(value.into()).unwrap()
    }

    #[test]
    fn parses_valid_provider_properties() {
        let mut props = HashMap::new();
        props.insert("Available".into(), owned(true));
        props.insert("TemperatureC".into(), owned(21.5_f64));
        props.insert("Condition".into(), owned("partly-cloudy"));
        props.insert("IsDay".into(), owned(false));
        props.insert("Location".into(), owned("  Rome\n "));
        props.insert("UpdatedAt".into(), owned(1_796_000_000_i64));
        props.insert("ProviderName".into(), owned("Open-Meteo"));

        let snapshot = parse_properties(&props, 1_796_000_500);
        assert!(snapshot.available);
        assert_eq!(snapshot.temperature_c, Some(21.5));
        assert_eq!(snapshot.condition, "partly-cloudy");
        assert!(!snapshot.is_day);
        assert_eq!(snapshot.location, "Rome");
        assert_eq!(snapshot.provider_name, "Open-Meteo");
    }

    #[test]
    fn rejects_stale_or_out_of_range_readings() {
        let mut props = HashMap::new();
        props.insert("Available".into(), owned(true));
        props.insert("TemperatureC".into(), owned(20.0_f64));
        props.insert("UpdatedAt".into(), owned(1_000_i64));
        props.insert("ProviderName".into(), owned("Custom"));
        let stale = parse_properties(&props, 1_000 + MAX_AGE_SECS + 1);
        assert!(!stale.available);
        assert_eq!(stale.provider_name, "Custom");

        props.insert("TemperatureC".into(), owned(f64::NAN));
        props.insert("UpdatedAt".into(), owned(1_000_i64));
        let nan = parse_properties(&props, 1_100);
        assert!(!nan.available);
    }

    #[test]
    fn maps_unknown_conditions_and_sanitizes_text() {
        assert_eq!(normalize_condition("tornado"), "unknown");
        assert_eq!(sanitize_text("Milan\x00\n", 64), "Milan");
        assert_eq!(sanitize_text("abcdef", 3), "abc");
    }

    #[test]
    fn settings_active_requires_auto_or_country_and_city() {
        assert!(!WeatherSettings::default().is_active());
        assert!(
            WeatherSettings {
                mode: WeatherMode::Auto,
                ..Default::default()
            }
            .is_active()
        );
        assert!(
            !WeatherSettings {
                mode: WeatherMode::Manual,
                country: "IT".into(),
                city: String::new(),
            }
            .is_active()
        );
        assert!(
            WeatherSettings {
                mode: WeatherMode::Manual,
                country: "IT".into(),
                city: "Rome".into(),
            }
            .is_active()
        );
    }
}
