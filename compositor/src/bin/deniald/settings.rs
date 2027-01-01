//! Rust-owned persistent Denial settings.
//!
//! Flutter owns presentation and typed shell models, but it never opens this
//! file.  Every mutation is revision checked and committed by deniald through
//! an fsync/rename transaction so compositor and shell settings cannot race.

use std::collections::BTreeMap;
use std::error::Error;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
#[cfg(test)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use smithay::input::keyboard::xkb;
use tracing::warn;

use denial_core::portal_protocol::{DesktopColorSchemePreference, DesktopThemeSnapshot};
use denial_core::topology::OutputTransform;

use super::atomic_file::{self, AtomicFileError};
use super::system_controls::Ringing;
use super::window_layout::{
    DEFAULT_SCROLLING_COLUMN_FRACTION, MIN_SCROLLING_COLUMN_FRACTION, WindowLayoutKind,
};
use system_defaults::{DefaultLayers, SystemDefaults};

pub(super) const SETTINGS_SCHEMA_VERSION: u64 = 30;
pub(super) const MIN_WORKSPACE_COUNT: u8 = 2;
pub(super) const MAX_WORKSPACE_COUNT: u8 = 9;
pub(super) const DEFAULT_WORKSPACE_COUNT: u8 = 4;
pub(super) const DEFAULT_CALLS_APP: &str = "org.denialwm.Calls";
/// Where the volume of `ringing` is under `sound`, and the least it can be:
/// an alarm at 0 would wake nobody. Phonewave's denial-sounds has the same.
fn ringing_volume_key(ringing: Ringing) -> (&'static str, f64) {
    match ringing {
        Ringing::Call => ("ringVolume", 0.0),
        Ringing::Alarm => ("alarmVolume", 0.15),
    }
}

pub(super) const DEFAULT_CLOCK_APP: &str = "org.denialwm.Clock";
pub(super) const DEFAULT_CAMERA_APP: &str = "org.denialwm.Camera";
const MAX_SETTINGS_BYTES: usize = 256 * 1024;
const MAX_APPLICATION_ENVIRONMENT_ENTRIES: usize = 256;
const MAX_APPLICATION_ENVIRONMENT_APPLICATIONS: usize = 256;
const MAX_DESKTOP_FILE_ID_BYTES: usize = 4096;
const MAX_APPLICATION_ENVIRONMENT_NAME_BYTES: usize = 256;
const MAX_APPLICATION_ENVIRONMENT_VALUE_BYTES: usize = 16 * 1024;
const MAX_KEYBOARD_LAYOUTS: usize = 8;
const MAX_KEYBOARD_OPTIONS: usize = 32;
const MAX_XKB_NAME_BYTES: usize = 64;
const MIN_REPEAT_DELAY_MS: u32 = 100;
const MAX_REPEAT_DELAY_MS: u32 = 5_000;
const MAX_REPEAT_RATE_HZ: u32 = 100;
const DEFAULT_REPEAT_DELAY_MS: u32 = 600;
const DEFAULT_REPEAT_RATE_HZ: u32 = 25;
pub(super) const MIN_TOUCHPAD_SCROLL_SPEED_FACTOR: f64 = 0.05;
pub(super) const MAX_TOUCHPAD_SCROLL_SPEED_FACTOR: f64 = 5.0;
const DEFAULT_TOUCHPAD_SCROLL_SPEED_FACTOR: f64 = 1.0;
pub(super) const MIN_TOUCHPAD_SCROLLING_LAYOUT_SWIPE_SPEED_FACTOR: f64 = 0.25;
pub(super) const MAX_TOUCHPAD_SCROLLING_LAYOUT_SWIPE_SPEED_FACTOR: f64 = 4.0;
const DEFAULT_TOUCHPAD_SCROLLING_LAYOUT_SWIPE_SPEED_FACTOR: f64 = 1.0;
pub(super) const MIN_SCROLLING_LAYOUT_WHEEL_SPEED: f64 = 0.25;
pub(super) const MAX_SCROLLING_LAYOUT_WHEEL_SPEED: f64 = 4.0;
const DEFAULT_SCROLLING_LAYOUT_WHEEL_SPEED: f64 = 1.0;
pub(super) const MIN_MOUSE_SPEED: f64 = -1.0;
pub(super) const MAX_MOUSE_SPEED: f64 = 1.0;
const DEFAULT_MOUSE_SPEED: f64 = 0.0;
const MIN_CURSOR_SIZE: u32 = 16;
pub(super) const DEFAULT_CURSOR_SIZE: u32 = 32;
const MAX_CURSOR_SIZE: u32 = 64;
/// How much larger than the screen's scale apps may be drawn.
const APPS_SCALE: std::ops::RangeInclusive<f64> = 1.0..=3.0;
#[cfg(test)]
static SETTINGS_TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
// This is a backend policy, not a literal GTK_IM_MODULE value. GTK's Wayland
// backend chooses its built-in input context automatically; Denial publishes
// the X11 arm through XSettings so an Xwayland GTK client sees only `xim`.
#[cfg(any(test, feature = "xwayland"))]
const GTK_INPUT_METHOD_BACKEND_FALLBACK: &str = "wayland:xim";

#[cfg(any(test, feature = "xwayland"))]
pub(super) fn x11_gtk_input_method_backend_fallback() -> &'static str {
    GTK_INPUT_METHOD_BACKEND_FALLBACK
        .split_once(':')
        .map(|(_, x11_backend)| x11_backend)
        .expect("GTK input-method backend fallback must contain Wayland and X11 arms")
}

/// Environment overrides applied only to processes launched by Denial.
///
/// The default map applies to every direct launch. A map keyed by the standard
/// desktop-file ID is layered over it for launches originating from that
/// desktop entry. A string sets a variable (including to the empty string),
/// while `null` removes it from the child environment.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct ApplicationEnvironment {
    default_overrides: BTreeMap<String, Option<String>>,
    application_overrides: BTreeMap<String, BTreeMap<String, Option<String>>>,
}

impl ApplicationEnvironment {
    fn from_document(document: &Map<String, Value>) -> Result<Self, SettingsError> {
        let Some(value) = document.get("applicationEnvironment") else {
            return Ok(Self::default());
        };
        let object = value.as_object().ok_or_else(|| {
            SettingsError::Document("settings applicationEnvironment must be an object".to_owned())
        })?;
        // Schema 11 stored the default map directly. Accept it here so loading
        // the document performs a lossless migration to the nested schema.
        if object
            .values()
            .all(|value| value.is_string() || value.is_null())
        {
            return Ok(Self {
                default_overrides: parse_environment_overrides(value, "default")?,
                application_overrides: BTreeMap::new(),
            });
        }

        for key in object.keys() {
            if !matches!(key.as_str(), "default" | "applications") {
                return Err(SettingsError::Document(format!(
                    "unknown application environment field {key:?}"
                )));
            }
        }
        let default_overrides = object
            .get("default")
            .map(|value| parse_environment_overrides(value, "default"))
            .transpose()?
            .unwrap_or_default();
        let applications = match object.get("applications") {
            Some(value) => value.as_object().cloned().ok_or_else(|| {
                SettingsError::Document(
                    "settings applicationEnvironment.applications must be an object".to_owned(),
                )
            })?,
            None => Map::new(),
        };
        if applications.len() > MAX_APPLICATION_ENVIRONMENT_APPLICATIONS {
            return Err(SettingsError::Document(format!(
                "application environment contains more than {MAX_APPLICATION_ENVIRONMENT_APPLICATIONS} applications"
            )));
        }
        let mut application_overrides = BTreeMap::new();
        for (desktop_file_id, value) in &applications {
            validate_desktop_file_id(desktop_file_id)?;
            application_overrides.insert(
                desktop_file_id.clone(),
                parse_environment_overrides(value, desktop_file_id)?,
            );
        }
        Ok(Self {
            default_overrides,
            application_overrides,
        })
    }

    fn write_to_document(&self, document: &mut Map<String, Value>) {
        let mut environment = Map::new();
        environment.insert(
            "default".to_owned(),
            serde_json::to_value(&self.default_overrides)
                .expect("validated default application environment serializes"),
        );
        environment.insert(
            "applications".to_owned(),
            serde_json::to_value(&self.application_overrides)
                .expect("validated per-application environments serialize"),
        );
        document.insert(
            "applicationEnvironment".to_owned(),
            Value::Object(environment),
        );
    }

    pub(super) fn allows_discovered_xmodifiers(&self, desktop_file_id: Option<&str>) -> bool {
        self.override_for("XMODIFIERS", desktop_file_id).is_none()
            && std::env::var_os("XMODIFIERS").is_none()
    }

    pub(super) fn apply(
        &self,
        command: &mut Command,
        desktop_file_id: Option<&str>,
        discovered_xmodifiers: Option<&OsStr>,
    ) {
        let inherited_xmodifiers = std::env::var_os("XMODIFIERS");
        apply_environment_overrides(command, &self.default_overrides);
        if let Some(overrides) = desktop_file_id
            .and_then(|desktop_file_id| self.application_overrides.get(desktop_file_id))
        {
            apply_environment_overrides(command, overrides);
        }
        if self.override_for("XMODIFIERS", desktop_file_id).is_none()
            && inherited_xmodifiers.is_none()
            && let Some(discovered_xmodifiers) = discovered_xmodifiers
        {
            command.env("XMODIFIERS", discovered_xmodifiers);
        }
    }

    fn override_for(&self, name: &str, desktop_file_id: Option<&str>) -> Option<&Option<String>> {
        desktop_file_id
            .and_then(|desktop_file_id| self.application_overrides.get(desktop_file_id))
            .and_then(|overrides| overrides.get(name))
            .or_else(|| self.default_overrides.get(name))
    }
}

fn parse_environment_overrides(
    value: &Value,
    scope: &str,
) -> Result<BTreeMap<String, Option<String>>, SettingsError> {
    let object = value.as_object().ok_or_else(|| {
        SettingsError::Document(format!(
            "application environment scope {scope:?} must be an object"
        ))
    })?;
    if object.len() > MAX_APPLICATION_ENVIRONMENT_ENTRIES {
        return Err(SettingsError::Document(format!(
            "application environment scope {scope:?} contains more than {MAX_APPLICATION_ENVIRONMENT_ENTRIES} variables"
        )));
    }
    let mut overrides = BTreeMap::new();
    for (name, value) in object {
        validate_environment_name(name)?;
        let value = match value {
            Value::String(value) => {
                validate_environment_value(name, value)?;
                Some(value.clone())
            }
            Value::Null => None,
            _ => {
                return Err(SettingsError::Document(format!(
                    "application environment variable {name} must be a string or null"
                )));
            }
        };
        overrides.insert(name.clone(), value);
    }
    Ok(overrides)
}

fn apply_environment_overrides(
    command: &mut Command,
    overrides: &BTreeMap<String, Option<String>>,
) {
    for (name, value) in overrides {
        match value {
            Some(value) => {
                command.env(name, value);
            }
            None => {
                command.env_remove(name);
            }
        }
    }
}

pub(super) fn load_application_environment() -> Result<ApplicationEnvironment, SettingsError> {
    Ok(read_effective_document()?.application_environment)
}

pub(super) fn load_cursor_size() -> Result<u32, SettingsError> {
    parse_cursor_size(&read_effective_document()?.document)
}

/// The effective document without a manager: the running session's copy, or
/// the user's file over the defaults a session would start with.
fn read_effective_document() -> Result<ParsedSettingsDocument, SettingsError> {
    if let Some(path) = runtime_settings_path()
        && let Some(bytes) = read_settings_file(&path)?
        && let Ok(parsed) = parse_document(&bytes)
    {
        return Ok(parsed);
    }
    let layers = starting_layers(
        &system_defaults::candidates(),
        shell_defaults_path().as_deref(),
    );
    let user = match read_settings_file(&settings_path()?)? {
        Some(bytes) => user_layer(&bytes)?,
        None => Map::new(),
    };
    parse_document_map(layers.under(&user))
}

/// Where the session publishes its effective document for other programs:
/// the user's file over every default, rewritten with each change.
fn runtime_settings_path() -> Option<PathBuf> {
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    runtime
        .is_absolute()
        .then(|| runtime.join("denial/settings.json"))
}

/// Where the shell's declared defaults are kept, so that the next session
/// has them before the shell starts.
fn shell_defaults_path() -> Option<PathBuf> {
    atomic_file::xdg_dir("XDG_STATE_HOME", ".local/state")
        .map(|state| state.join("denial/shell-settings-defaults.json"))
}

/// Denial's own complete document for this session's profile.
fn native_layer() -> Map<String, Value> {
    let (mut document, _, _) = default_document(denial_core::environment::mobile_shell_profile());
    // A missing lock means locked upright.
    document.insert(
        "rotationLock".to_owned(),
        serde_json::json!({"enabled": true, "orientation": 0}),
    );
    document
}

/// The defaults a session starts with: the shell's from the last session,
/// Denial's own, and the system's. A layer that cannot be read is left out.
fn starting_layers(defaults_candidates: &[PathBuf], shell_path: Option<&Path>) -> DefaultLayers {
    let system = match system_defaults::read(defaults_candidates) {
        Ok(Some((path, bytes))) => match SystemDefaults::parse(&path, bytes) {
            Ok(defaults) => Some(defaults),
            Err(error) => {
                warn!(%error, path = %path.display(), "ignoring invalid system settings defaults");
                None
            }
        },
        Ok(None) => None,
        Err(error) => {
            warn!(%error, "could not read the system settings defaults");
            None
        }
    };
    let shell = shell_path.and_then(|path| {
        let bytes = read_settings_file(path).ok()??;
        system_defaults::shell_layer(serde_json::from_slice(&bytes).ok()?).ok()
    });
    DefaultLayers::new(shell, native_layer(), system)
}

/// The user's file as a layer: older spellings of a key become the current
/// one first, so that a default never hides the user's value.
fn user_layer(bytes: &[u8]) -> Result<Map<String, Value>, SettingsError> {
    let mut user = parse_object(bytes)?;
    migrate_idle_timeouts(&mut user);
    Ok(user)
}

fn validate_environment_name(name: &str) -> Result<(), SettingsError> {
    let mut bytes = name.bytes();
    let valid = bytes
        .next()
        .is_some_and(|byte| byte == b'_' || byte.is_ascii_alphabetic())
        && bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric());
    if !valid || name.len() > MAX_APPLICATION_ENVIRONMENT_NAME_BYTES {
        return Err(SettingsError::Document(format!(
            "invalid environment variable name {name:?}"
        )));
    }
    Ok(())
}

pub(super) fn validate_desktop_file_id(desktop_file_id: &str) -> Result<(), SettingsError> {
    if desktop_file_id.is_empty()
        || desktop_file_id.len() > MAX_DESKTOP_FILE_ID_BYTES
        || !desktop_file_id.ends_with(".desktop")
        || desktop_file_id.contains('/')
        || desktop_file_id.contains('\0')
    {
        return Err(SettingsError::Document(format!(
            "invalid desktop-file ID {desktop_file_id:?}"
        )));
    }
    Ok(())
}

fn validate_environment_value(name: &str, value: &str) -> Result<(), SettingsError> {
    if value.len() > MAX_APPLICATION_ENVIRONMENT_VALUE_BYTES {
        return Err(SettingsError::Document(format!(
            "environment variable {name} exceeds {MAX_APPLICATION_ENVIRONMENT_VALUE_BYTES} bytes"
        )));
    }
    if value.contains('\0') {
        return Err(SettingsError::Document(format!(
            "environment variable {name} contains NUL"
        )));
    }
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct KeyboardLayout {
    pub(super) layout: String,
    #[serde(default)]
    pub(super) variant: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct KeyboardSettings {
    pub(super) layouts: Vec<KeyboardLayout>,
    #[serde(default)]
    pub(super) options: Vec<String>,
    #[serde(default = "default_repeat_delay_ms")]
    pub(super) repeat_delay_ms: u32,
    #[serde(default = "default_repeat_rate_hz")]
    pub(super) repeat_rate_hz: u32,
}

impl Default for KeyboardSettings {
    fn default() -> Self {
        Self {
            layouts: vec![KeyboardLayout {
                layout: "us".to_owned(),
                variant: String::new(),
            }],
            options: Vec::new(),
            repeat_delay_ms: DEFAULT_REPEAT_DELAY_MS,
            repeat_rate_hz: DEFAULT_REPEAT_RATE_HZ,
        }
    }
}

fn default_repeat_delay_ms() -> u32 {
    DEFAULT_REPEAT_DELAY_MS
}

fn default_repeat_rate_hz() -> u32 {
    DEFAULT_REPEAT_RATE_HZ
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct XkbNames {
    pub(super) layout: String,
    pub(super) variant: String,
    pub(super) options: String,
}

impl KeyboardSettings {
    pub(super) fn validate(&self) -> Result<(), SettingsError> {
        if self.layouts.is_empty() || self.layouts.len() > MAX_KEYBOARD_LAYOUTS {
            return Err(SettingsError::Keyboard(format!(
                "keyboard layouts must contain between 1 and {MAX_KEYBOARD_LAYOUTS} entries"
            )));
        }
        let mut identities = std::collections::HashSet::with_capacity(self.layouts.len());
        for layout in &self.layouts {
            validate_xkb_name(&layout.layout, false, "layout")?;
            validate_xkb_name(&layout.variant, true, "variant")?;
            if !identities.insert((&layout.layout, &layout.variant)) {
                return Err(SettingsError::Keyboard(format!(
                    "duplicate keyboard layout {} ({})",
                    layout.layout, layout.variant
                )));
            }
        }
        if self.options.len() > MAX_KEYBOARD_OPTIONS {
            return Err(SettingsError::Keyboard(format!(
                "keyboard options exceed the limit of {MAX_KEYBOARD_OPTIONS}"
            )));
        }
        let mut options = std::collections::HashSet::with_capacity(self.options.len());
        for option in &self.options {
            validate_xkb_option(option)?;
            if !options.insert(option) {
                return Err(SettingsError::Keyboard(format!(
                    "duplicate keyboard option {option}"
                )));
            }
        }
        if !(MIN_REPEAT_DELAY_MS..=MAX_REPEAT_DELAY_MS).contains(&self.repeat_delay_ms) {
            return Err(SettingsError::Keyboard(format!(
                "keyboard repeat delay must be within {MIN_REPEAT_DELAY_MS}..={MAX_REPEAT_DELAY_MS} ms"
            )));
        }
        if self.repeat_rate_hz > MAX_REPEAT_RATE_HZ {
            return Err(SettingsError::Keyboard(format!(
                "keyboard repeat rate must be within 0..={MAX_REPEAT_RATE_HZ} Hz"
            )));
        }
        Ok(())
    }

    pub(super) fn xkb_names(&self) -> XkbNames {
        XkbNames {
            layout: self
                .layouts
                .iter()
                .map(|layout| layout.layout.as_str())
                .collect::<Vec<_>>()
                .join(","),
            // Empty fields are significant: `us,de` with variants `,nodeadkeys`
            // applies the variant only to the second group.
            variant: self
                .layouts
                .iter()
                .map(|layout| layout.variant.as_str())
                .collect::<Vec<_>>()
                .join(","),
            options: self.options.join(","),
        }
    }

    /// Validates names against the installed XKB rules, not just the JSON
    /// grammar.  A typo must never make the graphical session unstartable.
    pub(super) fn compiled_layout_names(&self) -> Result<Vec<String>, SettingsError> {
        self.validate()?;
        let names = self.xkb_names();
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_names(
            &context,
            "evdev",
            "pc105",
            &names.layout,
            &names.variant,
            Some(names.options),
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .ok_or_else(|| {
            SettingsError::Keyboard("the configured XKB keymap could not be compiled".to_owned())
        })?;
        let layout_names = keymap.layouts().map(str::to_owned).collect::<Vec<_>>();
        if layout_names.len() != self.layouts.len() {
            return Err(SettingsError::Keyboard(format!(
                "XKB compiled {} groups for {} configured layouts",
                layout_names.len(),
                self.layouts.len()
            )));
        }
        Ok(layout_names)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct MouseSettings {
    pub(super) speed: f64,
    /// libinput's adaptive profile when on, its flat profile when off.
    pub(super) acceleration_enabled: bool,
    /// Reverses the wheel, independent of the touchpad's natural scrolling.
    pub(super) natural_scroll_enabled: bool,
}

impl Default for MouseSettings {
    fn default() -> Self {
        Self {
            speed: DEFAULT_MOUSE_SPEED,
            acceleration_enabled: true,
            natural_scroll_enabled: false,
        }
    }
}

impl MouseSettings {
    pub(super) fn validate(&self) -> Result<(), SettingsError> {
        if !self.speed.is_finite() || !(MIN_MOUSE_SPEED..=MAX_MOUSE_SPEED).contains(&self.speed) {
            return Err(SettingsError::Mouse(format!(
                "mouse speed must be within {MIN_MOUSE_SPEED}..={MAX_MOUSE_SPEED}"
            )));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct TouchpadSettings {
    pub(super) tap_to_click_enabled: bool,
    pub(super) natural_scroll_enabled: bool,
    pub(super) scroll_speed_factor: f64,
    pub(super) scrolling_layout_swipe_speed_factor: f64,
}

impl Default for TouchpadSettings {
    fn default() -> Self {
        Self {
            tap_to_click_enabled: true,
            natural_scroll_enabled: false,
            scroll_speed_factor: DEFAULT_TOUCHPAD_SCROLL_SPEED_FACTOR,
            scrolling_layout_swipe_speed_factor:
                DEFAULT_TOUCHPAD_SCROLLING_LAYOUT_SWIPE_SPEED_FACTOR,
        }
    }
}

impl TouchpadSettings {
    pub(super) fn validate(&self) -> Result<(), SettingsError> {
        if !self.scroll_speed_factor.is_finite()
            || !(MIN_TOUCHPAD_SCROLL_SPEED_FACTOR..=MAX_TOUCHPAD_SCROLL_SPEED_FACTOR)
                .contains(&self.scroll_speed_factor)
        {
            return Err(SettingsError::Touchpad(format!(
                "touchpad scroll speed factor must be within {MIN_TOUCHPAD_SCROLL_SPEED_FACTOR}..={MAX_TOUCHPAD_SCROLL_SPEED_FACTOR}"
            )));
        }
        if !self.scrolling_layout_swipe_speed_factor.is_finite()
            || !(MIN_TOUCHPAD_SCROLLING_LAYOUT_SWIPE_SPEED_FACTOR
                ..=MAX_TOUCHPAD_SCROLLING_LAYOUT_SWIPE_SPEED_FACTOR)
                .contains(&self.scrolling_layout_swipe_speed_factor)
        {
            return Err(SettingsError::Touchpad(format!(
                "touchpad scrolling-layout swipe speed factor must be within {MIN_TOUCHPAD_SCROLLING_LAYOUT_SWIPE_SPEED_FACTOR}..={MAX_TOUCHPAD_SCROLLING_LAYOUT_SWIPE_SPEED_FACTOR}"
            )));
        }
        Ok(())
    }
}

fn validate_xkb_name(value: &str, empty_allowed: bool, field: &str) -> Result<(), SettingsError> {
    if (!empty_allowed && value.is_empty())
        || value.len() > MAX_XKB_NAME_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'+' | b'-'))
    {
        return Err(SettingsError::Keyboard(format!(
            "invalid XKB {field} name {value:?}"
        )));
    }
    Ok(())
}

fn validate_xkb_option(value: &str) -> Result<(), SettingsError> {
    if value.is_empty()
        || value.len() > MAX_XKB_NAME_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'+' | b'-' | b':'))
    {
        return Err(SettingsError::Keyboard(format!(
            "invalid XKB option {value:?}"
        )));
    }
    Ok(())
}

#[derive(Debug)]
pub(super) enum SettingsError {
    Path(String),
    Io(std::io::Error),
    Json(serde_json::Error),
    Document(String),
    Keyboard(String),
    Mouse(String),
    Touchpad(String),
    Revision { expected: u64, actual: u64 },
    Conflict,
}

impl fmt::Display for SettingsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(reason)
            | Self::Document(reason)
            | Self::Keyboard(reason)
            | Self::Mouse(reason)
            | Self::Touchpad(reason) => formatter.write_str(reason),
            Self::Io(error) => write!(formatter, "settings I/O failed: {error}"),
            Self::Json(error) => write!(formatter, "settings JSON is invalid: {error}"),
            Self::Revision { expected, actual } => write!(
                formatter,
                "settings revision conflict: expected {expected}, current revision is {actual}"
            ),
            Self::Conflict => formatter
                .write_str("settings file changed outside Denial; reload it before saving again"),
        }
    }
}

impl Error for SettingsError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for SettingsError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for SettingsError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl From<AtomicFileError> for SettingsError {
    fn from(error: AtomicFileError) -> Self {
        match error {
            AtomicFileError::NotRegularFile(path) => Self::Path(format!(
                "refusing non-regular settings file {}",
                path.display()
            )),
            AtomicFileError::TooLarge { max_bytes } => {
                Self::Document(format!("settings document exceeds {max_bytes} bytes"))
            }
            AtomicFileError::ParentNotDirectory(parent) => Self::Path(format!(
                "settings directory {} is not a directory",
                parent.display()
            )),
            AtomicFileError::MissingParent(path) => {
                Self::Path(format!("settings path {} has no parent", path.display()))
            }
            AtomicFileError::MissingFileName(_) => {
                Self::Path("settings path has no file name".to_owned())
            }
            AtomicFileError::TempAllocationFailed(_) => {
                Self::Path("could not allocate a unique settings transaction file".to_owned())
            }
            AtomicFileError::Io(error) => Self::Io(error),
        }
    }
}

const MAX_SAVED_APP_LUTS: usize = 64;
const MAX_SAVED_APP_GRADES: usize = 64;
const MAX_SAVED_HDR_OUTPUTS: usize = 16;
const MAX_SAVED_DISPLAY_PROFILES: usize = 16;
const MAX_SAVED_NAME_BYTES: usize = 255;

/// The display color deniald restores at start. `denialctl color` changes
/// save it; the shell cannot replace it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub(super) struct ColorSettings {
    pub(super) correction: bool,
    pub(super) desktop_lut: Option<PathBuf>,
    pub(super) app_luts: BTreeMap<String, PathBuf>,
    /// The tuning editor's grades over those LUTs.
    pub(super) desktop_grade: Option<super::color_grade::Grade>,
    pub(super) app_grades: BTreeMap<String, super::color_grade::Grade>,
    /// Per connector name.
    pub(super) hdr: BTreeMap<String, super::output_color::HdrMode>,
    /// ICC profile paths per display identity (EDID make/model/serial).
    pub(super) icc: BTreeMap<String, PathBuf>,
}

impl Default for ColorSettings {
    fn default() -> Self {
        Self {
            correction: true,
            desktop_lut: None,
            app_luts: BTreeMap::new(),
            desktop_grade: None,
            app_grades: BTreeMap::new(),
            hdr: BTreeMap::new(),
            icc: BTreeMap::new(),
        }
    }
}

/// One change to the saved display color.
#[derive(Debug)]
pub(super) enum ColorChange {
    Correction(bool),
    DesktopLut(Option<PathBuf>),
    AppLut(String, Option<PathBuf>),
    /// None for a neutral grade.
    DesktopGrade(Option<super::color_grade::Grade>),
    AppGrade(String, Option<super::color_grade::Grade>),
    Hdr(String, Option<super::output_color::HdrMode>),
    /// A display identity and its ICC profile path.
    Icc(String, Option<PathBuf>),
}

impl ColorSettings {
    pub(super) fn with(mut self, change: ColorChange) -> Self {
        match change {
            ColorChange::Correction(enabled) => self.correction = enabled,
            ColorChange::DesktopLut(path) => self.desktop_lut = path,
            ColorChange::AppLut(app_id, Some(path)) => {
                self.app_luts.insert(app_id, path);
            }
            ColorChange::AppLut(app_id, None) => {
                self.app_luts.remove(&app_id);
            }
            ColorChange::DesktopGrade(grade) => self.desktop_grade = grade,
            ColorChange::AppGrade(app_id, Some(grade)) => {
                self.app_grades.insert(app_id, grade);
            }
            ColorChange::AppGrade(app_id, None) => {
                self.app_grades.remove(&app_id);
            }
            ColorChange::Hdr(output, Some(mode)) => {
                self.hdr.insert(output, mode);
            }
            ColorChange::Hdr(output, None) => {
                self.hdr.remove(&output);
            }
            ColorChange::Icc(display, Some(path)) => {
                self.icc.insert(display, path);
            }
            ColorChange::Icc(display, None) => {
                self.icc.remove(&display);
            }
        }
        self
    }

    fn validate(&self) -> Result<(), SettingsError> {
        let invalid = |message: String| Err(SettingsError::Document(message));
        if self.app_luts.len() > MAX_SAVED_APP_LUTS {
            return invalid(format!("color.appLuts exceeds {MAX_SAVED_APP_LUTS} apps"));
        }
        if self.hdr.len() > MAX_SAVED_HDR_OUTPUTS {
            return invalid(format!("color.hdr exceeds {MAX_SAVED_HDR_OUTPUTS} outputs"));
        }
        if self.icc.len() > MAX_SAVED_DISPLAY_PROFILES {
            return invalid(format!(
                "color.icc exceeds {MAX_SAVED_DISPLAY_PROFILES} displays"
            ));
        }
        if self.app_grades.len() > MAX_SAVED_APP_GRADES {
            return invalid(format!(
                "color.appGrades exceeds {MAX_SAVED_APP_GRADES} apps"
            ));
        }
        let grades = self.desktop_grade.iter().chain(self.app_grades.values());
        for grade in grades {
            grade
                .validate()
                .map_err(|error| SettingsError::Document(format!("color grade: {error}")))?;
        }
        let mut names = self
            .app_luts
            .keys()
            .chain(self.app_grades.keys())
            .chain(self.hdr.keys())
            .chain(self.icc.keys());
        if let Some(name) = names.find(|name| name.is_empty() || name.len() > MAX_SAVED_NAME_BYTES)
        {
            return invalid(format!("color has an invalid app or output name {name:?}"));
        }
        let mut paths = self
            .desktop_lut
            .iter()
            .chain(self.app_luts.values())
            .chain(self.icc.values());
        if let Some(path) = paths.find(|path| !path.is_absolute()) {
            return invalid(format!(
                "color LUT or profile path {} is not absolute",
                path.display()
            ));
        }
        let range = super::output_color::SDR_WHITE_RANGE;
        if let Some((output, mode)) = self
            .hdr
            .iter()
            .find(|(_, mode)| !range.contains(&mode.white))
        {
            return invalid(format!(
                "color.hdr.{output} SDR white {} is outside {}..={} cd/m²",
                mode.white,
                range.start(),
                range.end()
            ));
        }
        Ok(())
    }
}

/// The document sections deniald applies itself, parsed into their types.
#[derive(Clone)]
struct TypedSettings {
    keyboard: KeyboardSettings,
    mouse: MouseSettings,
    touchpad: TouchpadSettings,
    color: ColorSettings,
    color_scheme_preference: DesktopColorSchemePreference,
    allow_client_cursor_surfaces: bool,
    /// `layout.focusFollowsCursor`, read on every pointer motion.
    focus_follows_cursor: bool,
    /// `osk.resizeApps`, read for every phone window description.
    resize_apps_above_keyboard: bool,
    /// `automation.protocols`, read on every virtual pointer event.
    automation_protocols: bool,
    /// `power.phoneScreenWithMonitor`, read on every event-loop iteration.
    phone_screen_with_monitor: bool,
    window_layout_kind: WindowLayoutKind,
    scrolling_layout_default_column_width: f64,
    workspace_settings: WorkspaceSettings,
    locked_sensor_rotation: Option<OutputTransform>,
    prediction_languages: Vec<String>,
    active_prediction_language: Option<String>,
}

const DEFAULT_PERSIST_DEBOUNCE: Duration = Duration::from_millis(150);

struct PendingSettingsWrite {
    bytes: Vec<u8>,
    expected_disk_bytes: Option<Vec<u8>>,
}

struct SettingsPersistState {
    pending_write: Option<PendingSettingsWrite>,
    pending_theme: Option<super::application_theming::Theme>,
    /// The effective document to publish at the runtime path.
    pending_effective: Option<Map<String, Value>>,
    debounce_until: Option<Instant>,
    in_flight: bool,
    closing: bool,
    last_disk_bytes: Option<Vec<u8>>,
    #[cfg(test)]
    write_count: usize,
}

/// Coalesces rapid `settings.json` commits (and Kitty theme syncs) onto a
/// single `SCHED_OTHER` background thread so the `SCHED_RR` compositor loop
/// never blocks in `fsync()` / `sync_all()`. Flushes synchronously on `Drop`.
struct SettingsPersistWorker {
    shared: Arc<(Mutex<SettingsPersistState>, Condvar)>,
    debounce: Duration,
    handle: Option<JoinHandle<()>>,
}

impl SettingsPersistWorker {
    fn start(
        path: PathBuf,
        runtime_path: Option<PathBuf>,
        initial_disk_bytes: Option<Vec<u8>>,
        debounce: Duration,
        theme_syncer: Option<super::application_theming::ThemeSyncer>,
        initial_theme: Option<super::application_theming::Theme>,
    ) -> Result<Self, std::io::Error> {
        let shared = Arc::new((
            Mutex::new(SettingsPersistState {
                pending_write: None,
                pending_theme: initial_theme,
                pending_effective: None,
                debounce_until: None,
                in_flight: false,
                closing: false,
                last_disk_bytes: initial_disk_bytes,
                #[cfg(test)]
                write_count: 0,
            }),
            Condvar::new(),
        ));
        let worker_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("denial-settings-io".into())
            .spawn(move || {
                crate::cpu_scheduling::normalize_current_worker("settings-io");
                run_settings_persist_worker(
                    path,
                    runtime_path.as_deref(),
                    theme_syncer,
                    &worker_shared,
                );
            })?;
        Ok(Self {
            shared,
            debounce,
            handle: Some(handle),
        })
    }

    fn schedule(
        &self,
        bytes: Vec<u8>,
        expected_disk_bytes: Option<Vec<u8>>,
        theme: Option<super::application_theming::Theme>,
        effective: Map<String, Value>,
    ) {
        let (state, changed) = &*self.shared;
        {
            let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
            match &mut guard.pending_write {
                Some(existing) => {
                    // Keep the earliest pre-batch disk expectation so conflict
                    // checking compares against what was actually on disk before
                    // this coalesced batch started.
                    existing.bytes = bytes;
                }
                None => {
                    guard.pending_write = Some(PendingSettingsWrite {
                        bytes,
                        expected_disk_bytes,
                    });
                }
            }
            if let Some(theme) = theme {
                guard.pending_theme = Some(theme);
            }
            guard.pending_effective = Some(effective);
            guard.debounce_until = Instant::now().checked_add(self.debounce);
        }
        changed.notify_all();
    }

    /// Takes `bytes` as what the file holds now. An external reload read
    /// them while nothing was pending or in flight; the worker's own record
    /// still holds its last write, from before the outside edit.
    fn adopt_disk_bytes(&self, bytes: Option<Vec<u8>>) {
        let mut guard = self.shared.0.lock().unwrap_or_else(PoisonError::into_inner);
        guard.last_disk_bytes = bytes;
    }

    fn has_pending_or_in_flight(&self) -> bool {
        let guard = self.shared.0.lock().unwrap_or_else(PoisonError::into_inner);
        guard.pending_write.is_some() || guard.in_flight
    }

    #[cfg(test)]
    fn write_count(&self) -> usize {
        self.shared
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write_count
    }
}

impl Drop for SettingsPersistWorker {
    fn drop(&mut self) {
        let (state, changed) = &*self.shared;
        {
            let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.closing = true;
            guard.debounce_until = None;
        }
        changed.notify_all();
        if let Some(handle) = self.handle.take()
            && handle.join().is_err()
        {
            warn!("settings persistence worker panicked during shutdown");
        }
    }
}

fn run_settings_persist_worker(
    path: PathBuf,
    runtime_path: Option<&Path>,
    theme_syncer: Option<super::application_theming::ThemeSyncer>,
    shared: &(Mutex<SettingsPersistState>, Condvar),
) {
    let (state, changed) = shared;
    let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let has_work = guard.pending_write.is_some()
            || guard.pending_theme.is_some()
            || guard.pending_effective.is_some();
        if !has_work {
            if guard.closing {
                return;
            }
            guard = changed.wait(guard).unwrap_or_else(PoisonError::into_inner);
            continue;
        }
        if let Some(effective) = guard.pending_effective.take() {
            drop(guard);
            if let Some(runtime_path) = runtime_path {
                publish_effective(runtime_path, &effective);
            }
            guard = state.lock().unwrap_or_else(PoisonError::into_inner);
            continue;
        }
        if !guard.closing
            && let Some(deadline) = guard.debounce_until
        {
            let now = Instant::now();
            if now < deadline {
                let (next_guard, _) = changed
                    .wait_timeout(guard, deadline.saturating_duration_since(now))
                    .unwrap_or_else(PoisonError::into_inner);
                guard = next_guard;
                continue;
            }
        }
        let pending_write = guard.pending_write.take();
        let pending_theme = guard.pending_theme.take();
        let known_disk = guard.last_disk_bytes.clone();
        guard.debounce_until = None;
        if pending_write.is_some() {
            guard.in_flight = true;
        }
        drop(guard);

        let mut written_bytes = None;
        if let Some(pending) = pending_write {
            let expected = known_disk.or(pending.expected_disk_bytes);
            match commit_bytes_to_disk(&path, &pending.bytes, expected.as_deref()) {
                Ok(()) => written_bytes = Some(pending.bytes),
                Err(SettingsError::Conflict) => {
                    warn!(
                        path = %path.display(),
                        "skipped background settings write because the file changed externally"
                    );
                }
                Err(error) => {
                    warn!(
                        %error,
                        path = %path.display(),
                        "could not persist Denial settings in background"
                    );
                }
            }
        }
        if let (Some(syncer), Some(theme)) = (&theme_syncer, pending_theme) {
            syncer.apply(theme);
        }

        guard = state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.in_flight = false;
        if let Some(bytes) = written_bytes {
            guard.last_disk_bytes = Some(bytes);
            #[cfg(test)]
            {
                guard.write_count = guard.write_count.saturating_add(1);
            }
        }
        changed.notify_all();
    }
}

/// Writes the effective document where other programs read it. They read
/// the session's settings there in one piece, without layering the defaults
/// themselves.
fn publish_effective(runtime_path: &Path, document: &Map<String, Value>) {
    let result = render_document(document).and_then(|bytes| {
        atomic_file::atomic_replace_file(runtime_path, &bytes, true).map_err(SettingsError::from)
    });
    if let Err(error) = result {
        warn!(%error, path = %runtime_path.display(), "could not publish the effective Denial settings");
    }
}

fn commit_bytes_to_disk(
    path: &Path,
    bytes: &[u8],
    expected_disk_bytes: Option<&[u8]>,
) -> Result<(), SettingsError> {
    let temporary = atomic_file::write_temporary_file(path, bytes, true)?;
    let observed = match read_settings_file(path) {
        Ok(observed) => observed,
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
    };
    if observed.as_deref() != expected_disk_bytes {
        let _ = fs::remove_file(&temporary);
        return Err(SettingsError::Conflict);
    }
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(error.into());
    }
    atomic_file::sync_parent(path);
    Ok(())
}

pub(super) struct SettingsManager {
    persist_worker: Option<SettingsPersistWorker>,
    pub(super) rotation_lock_supported: bool,
    /// Normalized `0.0..=1.0` default slider position when `/etc/denial/ambient-display.json`
    /// declares a valid adjustable brightness range; `None` when unsupported.
    pub(super) always_on_brightness_default: Option<f64>,
    pub(super) current_sensor_rotation: OutputTransform,
    path: PathBuf,
    document: Map<String, Value>,
    revision: u64,
    typed: TypedSettings,
    /// Exact bytes last observed or committed by deniald. This catches an
    /// editor changing the file while the session is live, even if it forgets
    /// to update the human-visible revision field.
    persisted_bytes: Option<Vec<u8>>,
    /// Where system defaults are looked for, and every layer of defaults in
    /// use. `document` is them with the user's file over them; the file
    /// holds only changes.
    defaults_candidates: Vec<PathBuf>,
    layers: DefaultLayers,
    /// Where the effective document is published for other programs, and
    /// where the shell's declared defaults are kept for the next session.
    runtime_path: Option<PathBuf>,
    shell_defaults_path: Option<PathBuf>,
}

/// The files a settings manager reads and writes.
struct StorePaths {
    settings: PathBuf,
    defaults_candidates: Vec<PathBuf>,
    runtime: Option<PathBuf>,
    shell_defaults: Option<PathBuf>,
}

impl SettingsManager {
    pub(super) fn load() -> Result<Self, SettingsError> {
        let mut manager = Self::load_paths(StorePaths {
            settings: settings_path()?,
            defaults_candidates: system_defaults::candidates(),
            runtime: runtime_settings_path(),
            shell_defaults: shell_defaults_path(),
        })?;
        let theme_syncer = super::application_theming::ThemeSyncer::new();
        let initial_theme = theme_syncer
            .as_ref()
            .map(|_| super::application_theming::Theme::from_document(&manager.document));
        match SettingsPersistWorker::start(
            manager.path.clone(),
            manager.runtime_path.clone(),
            manager.persisted_bytes.clone(),
            DEFAULT_PERSIST_DEBOUNCE,
            theme_syncer,
            initial_theme,
        ) {
            Ok(worker) => manager.persist_worker = Some(worker),
            Err(error) => {
                warn!(%error, "could not start background settings persistence worker; falling back to synchronous commits");
            }
        }
        Ok(manager)
    }

    #[cfg(test)]
    fn enable_background_persist(&mut self, debounce: Duration) {
        self.persist_worker = Some(
            SettingsPersistWorker::start(
                self.path.clone(),
                self.runtime_path.clone(),
                self.persisted_bytes.clone(),
                debounce,
                None,
                None,
            )
            .expect("background settings worker should start"),
        );
    }

    #[cfg(test)]
    fn load_path(path: PathBuf) -> Result<Self, SettingsError> {
        Self::load_paths(StorePaths {
            settings: path,
            defaults_candidates: Vec::new(),
            runtime: None,
            shell_defaults: None,
        })
    }

    fn load_paths(paths: StorePaths) -> Result<Self, SettingsError> {
        let layers = starting_layers(&paths.defaults_candidates, paths.shell_defaults.as_deref());
        let path = paths.settings;
        let existing = read_settings_file(&path)?;
        let empty = || Self {
            persist_worker: None,
            rotation_lock_supported: false,
            always_on_brightness_default: None,
            current_sensor_rotation: OutputTransform::Normal,
            path: path.clone(),
            document: Map::new(),
            revision: 0,
            typed: default_document(false).2,
            persisted_bytes: existing.clone(),
            defaults_candidates: paths.defaults_candidates.clone(),
            layers: layers.clone(),
            runtime_path: paths.runtime.clone(),
            shell_defaults_path: paths.shell_defaults.clone(),
        };
        if let Some(bytes) = existing.as_deref() {
            match user_layer(bytes).and_then(|user| parse_document_map(layers.under(&user))) {
                Ok(parsed) => {
                    let mut manager = Self {
                        document: parsed.document,
                        revision: parsed.revision,
                        typed: parsed.typed,
                        ..empty()
                    };
                    if parsed.migrated
                        && let Err(error) = manager.persist_current()
                    {
                        warn!(%error, path = %manager.path.display(), "could not persist migrated Denial settings");
                    }
                    manager.publish_now();
                    return Ok(manager);
                }
                Err(error) => {
                    warn!(%error, path = %path.display(), "using safe settings defaults without overwriting the invalid file");
                }
            }
        }

        let parsed = parse_document_map(layers.under(&Map::new()))?;
        let mut manager = Self {
            document: parsed.document,
            revision: parsed.revision,
            typed: parsed.typed,
            ..empty()
        };
        if manager.persisted_bytes.is_none()
            && let Err(error) = manager.persist_current()
        {
            warn!(%error, path = %manager.path.display(), "could not create Denial settings; continuing with in-memory defaults");
        }
        manager.publish_now();
        Ok(manager)
    }

    /// Publishes the effective document from this thread, for when no
    /// worker runs yet.
    fn publish_now(&self) {
        if let Some(runtime_path) = &self.runtime_path {
            publish_effective(runtime_path, &self.document);
        }
    }

    /// The files whose edits reload the settings live besides the user's:
    /// each place system defaults may be, where its directory exists.
    pub(super) fn defaults_watch_paths(&self) -> Vec<PathBuf> {
        self.defaults_candidates
            .iter()
            .filter(|path| path.parent().is_some_and(Path::is_dir))
            .cloned()
            .collect()
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn revision(&self) -> u64 {
        self.revision
    }

    pub(super) fn keyboard(&self) -> &KeyboardSettings {
        &self.typed.keyboard
    }

    pub(super) fn mouse(&self) -> &MouseSettings {
        &self.typed.mouse
    }

    pub(super) fn touchpad(&self) -> &TouchpadSettings {
        &self.typed.touchpad
    }

    pub(super) fn color(&self) -> &ColorSettings {
        &self.typed.color
    }

    pub(super) fn theme_snapshot(&self) -> DesktopThemeSnapshot {
        DesktopThemeSnapshot::new(self.revision, self.typed.color_scheme_preference)
    }

    pub(super) fn allow_client_cursor_surfaces(&self) -> bool {
        self.typed.allow_client_cursor_surfaces
    }

    /// Enabled on-screen keyboard word suggestion languages (ISO 639-1 codes).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn prediction_languages(&self) -> &[String] {
        &self.typed.prediction_languages
    }

    /// Word suggestion languages active right now: either a single focused
    /// language picked with the OSK globe key, or every enabled language
    /// together.
    pub(super) fn active_prediction_languages(&self) -> Vec<String> {
        if self.typed.prediction_languages.len() > 1
            && let Some(active) = self.typed.active_prediction_language.as_ref()
            && self.typed.prediction_languages.contains(active)
        {
            return vec![active.clone()];
        }
        self.typed.prediction_languages.clone()
    }

    /// The window the cursor enters takes the keyboard focus.
    pub(super) fn focus_follows_cursor(&self) -> bool {
        self.typed.focus_follows_cursor
    }

    /// A phone app the on-screen keyboard types into is resized to the space
    /// above it, instead of the keyboard covering it.
    pub(super) fn resize_apps_above_keyboard(&self) -> bool {
        self.typed.resize_apps_above_keyboard
    }

    /// Programs that are not sandboxed may drive the pointer through
    /// `zwlr_virtual_pointer_manager_v1`. The user turns it on in Settings.
    pub(super) fn automation_protocols(&self) -> bool {
        self.typed.automation_protocols
    }

    /// The phone's built-in panel stays on beside a monitor. Off, a monitor
    /// that shows the desktop covers the panel as a closed lid does.
    pub(super) fn phone_screen_with_monitor(&self) -> bool {
        self.typed.phone_screen_with_monitor
    }

    pub(super) fn cursor_size(&self) -> u32 {
        parse_cursor_size(&self.document).unwrap_or(DEFAULT_CURSOR_SIZE)
    }

    /// How much larger than the screen's scale apps are drawn: Wayland apps
    /// but Droidloom, from their next start, and X11 apps through their DPI.
    /// The shell keeps the screen's scale.
    pub(super) fn apps_scale(&self) -> f64 {
        parse_apps_scale(&self.document).unwrap_or(1.0)
    }

    pub(super) fn keyboard_resize_step(&self) -> super::keyboard_resize::ResizeStep {
        parse_keyboard_resize_step(&self.document).unwrap_or_default()
    }

    /// The width of a new scrolling-layout column, as a fraction of the work
    /// area.
    pub(super) fn scrolling_layout_default_column_width(&self) -> f64 {
        self.typed.scrolling_layout_default_column_width
    }

    pub(super) fn window_layout_kind(&self) -> WindowLayoutKind {
        self.typed.window_layout_kind
    }

    pub(super) fn scrolling_layout_preserve_swap_sizes(&self) -> bool {
        parse_scrolling_layout_preserve_swap_sizes(&self.document).unwrap_or(true)
    }

    pub(super) fn scrolling_layout_wheel_settings(&self) -> ScrollingLayoutWheelSettings {
        parse_scrolling_layout_wheel_settings(&self.document).unwrap_or_default()
    }

    /// The lock screen offers the fingerprint unless the user turned it off.
    pub(super) fn fingerprint_unlock(&self) -> bool {
        self.document
            .get("lockScreen")
            .and_then(Value::as_object)
            .and_then(|lock| lock.get("fingerprintUnlock"))
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    /// The locked phone keeps its clock on the always-on display, where the
    /// device has one. On by default.
    pub(super) fn always_on_display(&self) -> bool {
        self.lock_screen_flag("alwaysOnDisplay")
    }

    /// How bright the always-on display stays (`lockScreen.alwaysOnBrightness`),
    /// normalized to `0.0..=1.0` across the panel profile's declared range;
    /// `None` when unset so the profile's default `brightness` code applies.
    pub(super) fn always_on_brightness(&self) -> Option<f64> {
        self.document
            .get("lockScreen")
            .and_then(Value::as_object)
            .and_then(|lock| lock.get("alwaysOnBrightness"))
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite())
            .map(|value| value.clamp(0.0, 1.0))
    }

    /// With the always-on display off, the dark phone still shows where its
    /// under-display fingerprint sensor is. On by default.
    pub(super) fn fingerprint_while_dark(&self) -> bool {
        self.lock_screen_flag("fingerprintWhileDark")
    }

    /// Whose picture the always-on display shows
    /// (`lockScreen.alwaysOnContent` and `lockScreen.alwaysOnApp`).
    pub(super) fn always_on_picture(&self) -> AlwaysOnPicture {
        let lock = self.document.get("lockScreen").and_then(Value::as_object);
        let text = |key| lock.and_then(|lock| lock.get(key)).and_then(Value::as_str);
        match text("alwaysOnContent") {
            Some("wallpaper" | "clock") => AlwaysOnPicture::Shell,
            Some("app") => AlwaysOnPicture::App(text("alwaysOnApp").unwrap_or_default().to_owned()),
            _ => AlwaysOnPicture::Newest,
        }
    }

    /// A live wallpaper pauses while an app shows over it, translucent or
    /// not (`appearance.pauseLiveWallpaperUnderApps`). Off by default.
    pub(super) fn pause_wallpaper_under_apps(&self) -> bool {
        self.document
            .get("appearance")
            .and_then(Value::as_object)
            .and_then(|appearance| appearance.get("pauseLiveWallpaperUnderApps"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    /// The touch controller's double tap wakes the phone
    /// (`power.doubleTapToWake`). On by default.
    pub(super) fn double_tap_to_wake(&self) -> bool {
        self.document
            .get("power")
            .and_then(Value::as_object)
            .and_then(|power| power.get("doubleTapToWake"))
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    /// Maximum frame-callback rate in Hz for windows on an inactive workspace
    /// while not shown in workspace overview (`layout.offWorkspaceFrameRate`).
    /// Defaults to 30 Hz; 0 disables throttling (`None`).
    pub(super) fn off_workspace_frame_rate(&self) -> Option<u32> {
        let value = self
            .document
            .get("layout")
            .and_then(Value::as_object)
            .and_then(|layout| layout.get("offWorkspaceFrameRate"))
            .and_then(Value::as_u64)
            .unwrap_or(u64::from(DEFAULT_OFF_WORKSPACE_FRAME_RATE));
        if value == 0 {
            None
        } else {
            Some(value.clamp(1, u64::from(MAX_OFF_WORKSPACE_FRAME_RATE)) as u32)
        }
    }

    fn lock_screen_flag(&self, key: &str) -> bool {
        self.document
            .get("lockScreen")
            .and_then(Value::as_object)
            .and_then(|lock| lock.get(key))
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    /// Whether the built-in panel's brightness follows the light around it.
    pub(super) fn automatic_brightness(&self) -> bool {
        self.document
            .get("display")
            .and_then(|display| display.get("automaticBrightness"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    /// Night light (`display.nightLight`): off by default.
    pub(super) fn night_light(&self) -> super::night_light::NightLightSettings {
        super::night_light::NightLightSettings::from_document(
            self.document
                .get("display")
                .and_then(|display| display.get("nightLight")),
        )
    }

    /// The desktop entry of the calls app, the one app whose call window may
    /// show over the lock screen while its call notification stands.
    pub(super) fn calls_app(&self) -> &str {
        self.document
            .get("lockScreen")
            .and_then(Value::as_object)
            .and_then(|lock| lock.get("callsApp"))
            .and_then(Value::as_str)
            .filter(|app| !app.is_empty())
            .unwrap_or(DEFAULT_CALLS_APP)
    }

    /// The desktop entry of the clock app whose ringing alarm window may show
    /// over the lock screen while its `alarm.ringing` notification stands.
    pub(super) fn clock_app(&self) -> &str {
        self.document
            .get("lockScreen")
            .and_then(Value::as_object)
            .and_then(|lock| lock.get("clockApp"))
            .and_then(Value::as_str)
            .filter(|app| !app.is_empty())
            .unwrap_or(DEFAULT_CLOCK_APP)
    }

    /// The desktop entry of the app the lock screen's camera button opens. It
    /// shows over the lock screen on the terms of [`super::lock_camera`].
    pub(super) fn camera_app(&self) -> &str {
        self.document
            .get("lockScreen")
            .and_then(Value::as_object)
            .and_then(|lock| lock.get("cameraApp"))
            .and_then(Value::as_str)
            .map(|app| app.strip_suffix(".desktop").unwrap_or(app))
            .filter(|app| !app.is_empty())
            .unwrap_or(DEFAULT_CAMERA_APP)
    }

    /// How loud `ringing` is, 0 to 1: `sound.ringVolume` for calls,
    /// `sound.alarmVolume` for alarms and timers.
    pub(super) fn ringing_volume(&self, ringing: Ringing) -> f64 {
        const DEFAULT: f64 = 0.8;
        let (key, least) = ringing_volume_key(ringing);
        self.document
            .get("sound")
            .and_then(|sound| sound.get(key))
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite())
            .unwrap_or(DEFAULT)
            .clamp(least, 1.0)
    }

    /// The sound of notifications (`sound.notificationTone`): empty for the
    /// default, `none`, `denial:NAME`, or a file's absolute path.
    pub(super) fn notification_tone(&self) -> &str {
        self.document
            .get("sound")
            .and_then(|sound| sound.get("notificationTone"))
            .and_then(Value::as_str)
            .unwrap_or("")
    }

    /// How loud notifications sound (`sound.notificationVolume`, 0 to 1,
    /// default 0.6).
    pub(super) fn notification_volume(&self) -> f64 {
        const DEFAULT_NOTIFICATION_VOLUME: f64 = 0.6;
        self.document
            .get("sound")
            .and_then(|sound| sound.get("notificationVolume"))
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite())
            .map_or(DEFAULT_NOTIFICATION_VOLUME, |value| value.clamp(0.0, 1.0))
    }

    /// Whether calls and notifications vibrate and make no sound
    /// (`sound.silent`).
    pub(super) fn silent(&self) -> bool {
        self.document
            .get("sound")
            .and_then(|sound| sound.get("silent"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    /// How strongly a notification vibrates (`sound.notificationVibration`, 0
    /// to 1, default 1).
    pub(super) fn notification_vibration(&self) -> f64 {
        self.document
            .get("sound")
            .and_then(|sound| sound.get("notificationVibration"))
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite())
            .map_or(1.0, |value| value.clamp(0.0, 1.0))
    }

    /// Whether notifications hold back popups and sound
    /// (`notifications.doNotDisturb`).
    pub(super) fn do_not_disturb(&self) -> bool {
        self.document
            .get("notifications")
            .and_then(|notifications| notifications.get("doNotDisturb"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    /// Persists a new volume of `ringing` (0 to 1, quantized to whole percents)
    /// and returns `(previous, applied)`.
    pub(super) fn set_ringing_volume(
        &mut self,
        ringing: Ringing,
        level: f64,
    ) -> Result<(f64, f64), SettingsError> {
        let (key, least) = ringing_volume_key(ringing);
        let previous = self.ringing_volume(ringing);
        let applied = (level.clamp(least, 1.0) * 100.0).round() / 100.0;
        if (applied - previous).abs() < 1e-6
            && self
                .document
                .get("sound")
                .and_then(Value::as_object)
                .and_then(|sound| sound.get(key))
                .is_some()
        {
            return Ok((previous, applied));
        }
        let mut document = self.document.clone();
        document.insert("revision".to_owned(), Value::from(self.next_revision()?));
        if !document.get("sound").is_some_and(Value::is_object) {
            document.insert("sound".to_owned(), Value::Object(Map::new()));
        }
        if let Some(sound) = document.get_mut("sound").and_then(Value::as_object_mut) {
            sound.insert(key.to_owned(), Value::from(applied));
        }
        let prepared = self.prepare(document, self.typed.clone())?;
        self.commit(prepared)?;
        Ok((previous, applied))
    }

    /// Where a shoulder trigger touches for an app: a fraction of the phone's
    /// screen, `trigger` 0 left and 1 right.
    pub(super) fn trigger_point(&self, app_id: &str, trigger: usize) -> Option<(f64, f64)> {
        let side = ["left", "right"].get(trigger)?;
        let point = self
            .document
            .get("phoneTriggers")?
            .get(app_id)?
            .get(side)?
            .as_array()?;
        let [x, y] = point.as_slice() else {
            return None;
        };
        let (x, y) = (x.as_f64()?, y.as_f64()?);
        ((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)).then_some((x, y))
    }

    /// The user's lights: which are on, in which colour, and whether they go
    /// dark with the screen (by default they do).
    pub(super) fn lights(&self) -> super::lights::LightSettings {
        let Some(section) = self.document.get("lights").and_then(Value::as_object) else {
            return super::lights::LightSettings::default();
        };
        let lights = section
            .get("leds")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(name, light)| {
                let color = light
                    .get("color")
                    .and_then(Value::as_str)
                    .and_then(super::lights::parse_color)?;
                Some(super::lights::LightSetting {
                    name: name.clone(),
                    on: light.get("on").and_then(Value::as_bool).unwrap_or(false),
                    color,
                })
            })
            .collect();
        super::lights::LightSettings {
            off_with_screen: section
                .get("offWithScreen")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            lights,
        }
    }

    /// Bypass charging: the switch for now (`charging.bypass`), the app rule
    /// (`charging.bypassForApps`) with its apps (`charging.bypassApps`) and
    /// other sessions (`charging.bypassOtherSessions`), and the floor
    /// (`charging.bypassFloor`, `charging.bypassMargin`). Off by default.
    pub(super) fn charging(&self) -> super::charge_hold::ChargingSettings {
        use super::charge_hold::{DEFAULT_FLOOR, DEFAULT_MARGIN};
        let section = self.document.get("charging").and_then(Value::as_object);
        let field = |key: &str| section.and_then(|section| section.get(key));
        let flag = |key: &str| field(key).and_then(Value::as_bool).unwrap_or(false);
        let percent = |key: &str, default: u8, range: std::ops::RangeInclusive<u8>| {
            field(key).and_then(Value::as_u64).map_or(default, |value| {
                value.clamp(u64::from(*range.start()), u64::from(*range.end())) as u8
            })
        };
        super::charge_hold::ChargingSettings {
            bypass: flag("bypass"),
            for_apps: flag("bypassForApps"),
            other_sessions: flag("bypassOtherSessions"),
            floor: percent("bypassFloor", DEFAULT_FLOOR, 0..=90),
            margin: percent("bypassMargin", DEFAULT_MARGIN, 1..=50),
            apps: field("bypassApps")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|app| !app.is_empty())
                .map(str::to_owned)
                .collect(),
        }
    }

    /// Weather provider configuration (`weather.mode`, `weather.country`,
    /// `weather.city`). Off by default.
    pub(super) fn weather(&self) -> super::weather::WeatherSettings {
        let section = self.document.get("weather").and_then(Value::as_object);
        let text = |key: &str| {
            section
                .and_then(|section| section.get(key))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default()
        };
        let mode = super::weather::WeatherMode::parse(text("mode"));
        let country = text("country").to_ascii_uppercase();
        let city = text("city").to_owned();
        super::weather::WeatherSettings {
            mode,
            country,
            city,
        }
    }

    /// Turns bypass charging on or off, keeping its apps.
    pub(super) fn prepare_charging_bypass(
        &self,
        expected_revision: u64,
        bypass: bool,
    ) -> Result<PreparedSettingsUpdate, SettingsError> {
        self.check_revision(expected_revision)?;
        let mut document = self.document.clone();
        document.insert("revision".to_owned(), Value::from(self.next_revision()?));
        let charging = document
            .entry("charging")
            .or_insert_with(|| Value::Object(Map::new()));
        if !charging.is_object() {
            *charging = Value::Object(Map::new());
        }
        if let Value::Object(charging) = charging {
            charging.insert("bypass".to_owned(), Value::Bool(bypass));
        }
        self.prepare(document, self.typed.clone())
    }

    pub(super) fn workspace_settings(&self) -> WorkspaceSettings {
        self.typed.workspace_settings
    }

    pub(super) fn document_json(&self) -> Result<String, SettingsError> {
        let mut document = self.document.clone();
        document.insert(
            "rotationLockSupported".to_owned(),
            Value::Bool(self.rotation_lock_supported),
        );
        document.insert(
            "alwaysOnBrightnessSupported".to_owned(),
            Value::Bool(self.always_on_brightness_default.is_some()),
        );
        if let Some(default_level) = self.always_on_brightness_default {
            document.insert(
                "alwaysOnBrightnessDefault".to_owned(),
                Value::from(default_level),
            );
        }
        let bytes = render_document(&document)?;
        String::from_utf8(bytes)
            .map_err(|_| SettingsError::Document("settings JSON was not UTF-8".to_owned()))
    }

    /// The saved device rotation is independent of each panel's manual baseline.
    pub(super) fn locked_sensor_rotation(&self) -> Option<OutputTransform> {
        self.typed.locked_sensor_rotation
    }

    pub(super) fn replace_invalid_keyboard_with_default(&mut self) {
        let keyboard = KeyboardSettings::default();
        self.document.insert(
            "keyboard".to_owned(),
            serde_json::to_value(&keyboard).expect("default keyboard settings serialize"),
        );
        self.typed.keyboard = keyboard;
    }

    pub(super) fn prepare_shell_update(
        &self,
        expected_revision: u64,
        shell_json: &str,
    ) -> Result<PreparedSettingsUpdate, SettingsError> {
        self.check_revision(expected_revision)?;
        if shell_json.len() > MAX_SETTINGS_BYTES {
            return Err(SettingsError::Document(format!(
                "settings document exceeds {MAX_SETTINGS_BYTES} bytes"
            )));
        }
        let mut incoming = serde_json::from_str::<Value>(shell_json)?
            .as_object()
            .cloned()
            .ok_or_else(|| SettingsError::Document("settings root must be an object".to_owned()))?;
        let version = incoming
            .get("version")
            .and_then(Value::as_u64)
            .ok_or_else(|| SettingsError::Document("settings version is missing".to_owned()))?;
        if version != SETTINGS_SCHEMA_VERSION {
            return Err(SettingsError::Document(format!(
                "settings version {version} is not supported; expected {SETTINGS_SCHEMA_VERSION}"
            )));
        }

        // The shell says what its own defaults are with each write; they
        // are the lowest layer under the user's settings.
        let layers = match incoming.remove("shellDefaults") {
            Some(declared) => {
                let declared = system_defaults::shell_layer(declared)?;
                let unchanged = self.layers.shell().is_some_and(|shell| {
                    system_defaults::same(
                        &Value::Object(shell.clone()),
                        &Value::Object(declared.clone()),
                    )
                });
                (!unchanged).then(|| self.layers.with_shell(declared))
            }
            None => None,
        };
        // Older shell projections can omit this new section. Omission must
        // not unlock a persisted policy during an unrelated preference save.
        if !incoming.contains_key("rotationLock")
            && let Some(policy) = self.document.get("rotationLock")
        {
            incoming.insert("rotationLock".to_owned(), policy.clone());
        }
        // Keys the shell leaves out keep what the defaults give. The shell
        // built this document over the defaults in use: when its own change,
        // what differs from the old ones is the user's, and lies over the
        // new ones, so a default the shell changes reaches everyone who left
        // it alone.
        incoming = match &layers {
            Some(layers) => layers.under(&self.layers.user_part(&self.layers.under(&incoming))),
            None => self.layers.under(&incoming),
        };
        // A shell requests only enabled/disabled. The frozen orientation is
        // captured from the applied native state, never from a sensor reading
        // waiting to be applied or an untrusted shell-provided transform.
        incoming.remove("rotationLockSupported");
        incoming.remove("alwaysOnBrightnessSupported");
        incoming.remove("alwaysOnBrightnessDefault");
        let locked_sensor_rotation = self.capture_rotation_lock(&mut incoming)?;

        // Native-owned fields can be echoed by Flutter but can never be
        // replaced through the shell-document request.
        incoming.remove("revision");
        incoming.remove("keyboard");
        incoming.remove("mouse");
        incoming.remove("touchpad");
        incoming.remove("color");
        incoming.insert("version".to_owned(), Value::from(SETTINGS_SCHEMA_VERSION));
        incoming.insert("revision".to_owned(), Value::from(self.next_revision()?));
        incoming.insert(
            "keyboard".to_owned(),
            serde_json::to_value(&self.typed.keyboard)
                .expect("validated keyboard settings serialize"),
        );
        incoming.insert(
            "mouse".to_owned(),
            serde_json::to_value(&self.typed.mouse).expect("validated mouse settings serialize"),
        );
        incoming.insert(
            "touchpad".to_owned(),
            serde_json::to_value(&self.typed.touchpad)
                .expect("validated touchpad settings serialize"),
        );
        incoming.insert(
            "color".to_owned(),
            serde_json::to_value(&self.typed.color).expect("validated color settings serialize"),
        );
        let color_scheme_preference = parse_color_scheme_preference(&incoming)?;
        let allow_client_cursor_surfaces = parse_allow_client_cursor_surfaces(&incoming)?;
        parse_cursor_size(&incoming)?;
        parse_apps_scale(&incoming)?;
        let window_layout_kind = parse_window_layout_kind(&incoming)?;
        parse_keyboard_resize_step(&incoming)?;
        let scrolling_layout_default_column_width =
            parse_scrolling_layout_default_column_width(&incoming)?;
        parse_scrolling_layout_wheel_settings(&incoming)?;
        parse_scrolling_layout_preserve_swap_sizes(&incoming)?;
        let workspace_settings = parse_workspace_settings(&incoming)?;
        let focus_follows_cursor = parse_focus_follows_cursor(&incoming)?;
        let resize_apps_above_keyboard = parse_resize_apps_above_keyboard(&incoming)?;
        let automation_protocols = parse_automation_protocols(&incoming)?;
        let phone_screen_with_monitor = parse_phone_screen_with_monitor(&incoming)?;
        let (prediction_languages, active_prediction_language) =
            parse_prediction_languages(&incoming)?;
        self.prepare_against(
            incoming,
            TypedSettings {
                color_scheme_preference,
                allow_client_cursor_surfaces,
                focus_follows_cursor,
                resize_apps_above_keyboard,
                automation_protocols,
                phone_screen_with_monitor,
                window_layout_kind,
                scrolling_layout_default_column_width,
                workspace_settings,
                locked_sensor_rotation,
                prediction_languages,
                active_prediction_language,
                ..self.typed.clone()
            },
            self.persisted_bytes.clone(),
            layers,
        )
    }

    /// Moves the rotation lock to `rotation`, as the device is held now.
    pub(super) fn prepare_locked_rotation(
        &self,
        rotation: OutputTransform,
    ) -> Result<PreparedSettingsUpdate, SettingsError> {
        let mut document = self.document.clone();
        document.insert("revision".to_owned(), Value::from(self.next_revision()?));
        document.insert(
            "rotationLock".to_owned(),
            serde_json::json!({
                "enabled": true,
                "orientation": rotation_degrees(rotation),
            }),
        );
        self.prepare(
            document,
            TypedSettings {
                locked_sensor_rotation: Some(rotation),
                ..self.typed.clone()
            },
        )
    }

    fn capture_rotation_lock(
        &self,
        document: &mut Map<String, Value>,
    ) -> Result<Option<OutputTransform>, SettingsError> {
        let enabled = rotation_lock_enabled(document)?;
        let rotation = if enabled {
            match self
                .locked_sensor_rotation()
                .unwrap_or(self.current_sensor_rotation)
            {
                OutputTransform::Rotate90 => OutputTransform::Rotate90,
                OutputTransform::Rotate180 => OutputTransform::Rotate180,
                OutputTransform::Rotate270 => OutputTransform::Rotate270,
                _ => OutputTransform::Normal,
            }
        } else {
            OutputTransform::Normal
        };
        document.insert(
            "rotationLock".to_owned(),
            serde_json::json!({
                "enabled": enabled,
                "orientation": rotation_degrees(rotation),
            }),
        );

        Ok(enabled.then_some(rotation))
    }

    pub(super) fn prepare_keyboard_update(
        &self,
        expected_revision: u64,
        keyboard: KeyboardSettings,
    ) -> Result<PreparedSettingsUpdate, SettingsError> {
        self.check_revision(expected_revision)?;
        keyboard.compiled_layout_names()?;
        let mut document = self.document.clone();
        document.insert("revision".to_owned(), Value::from(self.next_revision()?));
        document.insert(
            "keyboard".to_owned(),
            serde_json::to_value(&keyboard).expect("validated keyboard settings serialize"),
        );
        self.prepare(
            document,
            TypedSettings {
                keyboard,
                ..self.typed.clone()
            },
        )
    }

    pub(super) fn prepare_touchpad_update(
        &self,
        expected_revision: u64,
        touchpad: TouchpadSettings,
    ) -> Result<PreparedSettingsUpdate, SettingsError> {
        self.check_revision(expected_revision)?;
        touchpad.validate()?;
        let mut document = self.document.clone();
        document.insert("revision".to_owned(), Value::from(self.next_revision()?));
        document.insert(
            "touchpad".to_owned(),
            serde_json::to_value(&touchpad).expect("validated touchpad settings serialize"),
        );
        self.prepare(
            document,
            TypedSettings {
                touchpad,
                ..self.typed.clone()
            },
        )
    }

    pub(super) fn prepare_mouse_update(
        &self,
        expected_revision: u64,
        mouse: MouseSettings,
    ) -> Result<PreparedSettingsUpdate, SettingsError> {
        self.check_revision(expected_revision)?;
        mouse.validate()?;
        let mut document = self.document.clone();
        document.insert("revision".to_owned(), Value::from(self.next_revision()?));
        document.insert(
            "mouse".to_owned(),
            serde_json::to_value(&mouse).expect("validated mouse settings serialize"),
        );
        self.prepare(
            document,
            TypedSettings {
                mouse,
                ..self.typed.clone()
            },
        )
    }

    pub(super) fn prepare_color_update(
        &self,
        expected_revision: u64,
        color: ColorSettings,
    ) -> Result<PreparedSettingsUpdate, SettingsError> {
        self.check_revision(expected_revision)?;
        color.validate()?;
        let mut document = self.document.clone();
        document.insert("revision".to_owned(), Value::from(self.next_revision()?));
        document.insert(
            "color".to_owned(),
            serde_json::to_value(&color).expect("validated color settings serialize"),
        );
        self.prepare(
            document,
            TypedSettings {
                color,
                ..self.typed.clone()
            },
        )
    }

    /// Builds a normal settings transaction from a document changed outside
    /// deniald. The revision stored in an editor's copy is deliberately
    /// ignored: revisions serialize live writers, so only the active manager
    /// may allocate the next one.
    ///
    /// Removing the document is treated as restoring defaults. Invalid files
    /// remain untouched and the caller keeps the last known-good live state.
    pub(super) fn prepare_external_reload(
        &self,
    ) -> Result<Option<PreparedSettingsUpdate>, SettingsError> {
        if self
            .persist_worker
            .as_ref()
            .is_some_and(SettingsPersistWorker::has_pending_or_in_flight)
        {
            return Ok(None);
        }
        let observed = read_settings_file(&self.path)?;
        let layers = self
            .observe_defaults()?
            .map(|system| self.layers.with_system(system));
        if observed == self.persisted_bytes && layers.is_none() {
            return Ok(None);
        }
        let user = match observed.as_deref() {
            Some(bytes) => user_layer(bytes)?,
            None => Map::new(),
        };
        let parsed = parse_document_map(layers.as_ref().unwrap_or(&self.layers).under(&user))?;
        let (mut document, mut typed) = (parsed.document, parsed.typed);
        // Live editor changes have the same freeze-current semantics as a
        // shell toggle. Only startup restores the persisted native orientation.
        document.remove("rotationLockSupported");
        document.remove("alwaysOnBrightnessSupported");
        document.remove("alwaysOnBrightnessDefault");
        typed.locked_sensor_rotation = self.capture_rotation_lock(&mut document)?;
        // Grammar validation is not enough for an external keymap edit. Do
        // the installed-XKB preflight before any live input state is changed.
        typed.keyboard.compiled_layout_names()?;
        document.insert("version".to_owned(), Value::from(SETTINGS_SCHEMA_VERSION));
        document.insert("revision".to_owned(), Value::from(self.next_revision()?));
        let mut prepared = self.prepare_against(document, typed, observed, layers)?;
        prepared.read_from_disk = true;
        Ok(Some(prepared))
    }

    /// The system defaults when they changed since the ones in use: none
    /// when unchanged, `Some(None)` when they are gone. An invalid file
    /// keeps the last valid defaults, as an invalid user edit does.
    fn observe_defaults(&self) -> Result<Option<Option<SystemDefaults>>, SettingsError> {
        let observed = system_defaults::read(&self.defaults_candidates)?;
        let unchanged = match (&observed, self.layers.system()) {
            (None, None) => true,
            (Some((path, bytes)), Some(in_use)) => *path == in_use.path && *bytes == in_use.bytes,
            _ => false,
        };
        if unchanged {
            return Ok(None);
        }
        match observed {
            None => Ok(Some(None)),
            Some((path, bytes)) => {
                SystemDefaults::parse(&path, bytes).map(|parsed| Some(Some(parsed)))
            }
        }
    }

    pub(super) fn commit(
        &mut self,
        mut prepared: PreparedSettingsUpdate,
    ) -> Result<(), SettingsError> {
        if prepared.target != self.path {
            return Err(SettingsError::Path(
                "prepared settings target does not match the active store".to_owned(),
            ));
        }
        if prepared.unchanged {
            prepared.committed = true;
            return Ok(());
        }
        if self.persist_worker.is_some() {
            prepared.committed = true;
            self.document = std::mem::take(&mut prepared.document);
            self.revision = prepared.revision;
            std::mem::swap(&mut self.typed, &mut prepared.typed);
            self.adopt_layers(prepared.layers.take());
            let Some(worker) = &self.persist_worker else {
                unreachable!("checked above");
            };
            let bytes = std::mem::take(&mut prepared.bytes);
            self.persisted_bytes = Some(bytes.clone());
            let theme = Some(super::application_theming::Theme::from_document(
                &self.document,
            ));
            if prepared.read_from_disk {
                worker.adopt_disk_bytes(prepared.expected_disk_bytes.clone());
            }
            worker.schedule(
                bytes,
                prepared.expected_disk_bytes.take(),
                theme,
                self.document.clone(),
            );
            return Ok(());
        }
        if read_settings_file(&self.path)? != prepared.expected_disk_bytes {
            return Err(SettingsError::Conflict);
        }
        let temporary = prepared.temporary.as_ref().ok_or_else(|| {
            SettingsError::Path("missing prepared settings temporary file".into())
        })?;
        fs::rename(temporary, &self.path)?;
        prepared.committed = true;
        self.document = std::mem::take(&mut prepared.document);
        self.revision = prepared.revision;
        std::mem::swap(&mut self.typed, &mut prepared.typed);
        self.adopt_layers(prepared.layers.take());
        self.persisted_bytes = Some(std::mem::take(&mut prepared.bytes));
        // Rename is the transaction's point of no return. Keep memory and the
        // live keyboard aligned with the renamed file even on filesystems
        // which reject directory fsync; reporting a failed commit here would
        // cause the caller to roll back a configuration that is on disk.
        atomic_file::sync_parent(&self.path);
        self.publish_now();
        Ok(())
    }

    /// Takes the layers a commit was prepared against. Shell defaults that
    /// changed are kept for the next session's start.
    fn adopt_layers(&mut self, layers: Option<DefaultLayers>) {
        let Some(layers) = layers else {
            return;
        };
        let shell_changed = layers.shell() != self.layers.shell();
        self.layers = layers;
        if let (true, Some(path), Some(shell)) = (
            shell_changed,
            &self.shell_defaults_path,
            self.layers.shell(),
        ) {
            let result = render_document(shell).and_then(|bytes| {
                atomic_file::atomic_replace_file(path, &bytes, true).map_err(SettingsError::from)
            });
            if let Err(error) = result {
                warn!(%error, path = %path.display(), "could not keep the shell's settings defaults");
            }
        }
    }

    fn check_revision(&self, expected: u64) -> Result<(), SettingsError> {
        if expected != self.revision {
            return Err(SettingsError::Revision {
                expected,
                actual: self.revision,
            });
        }
        Ok(())
    }

    fn next_revision(&self) -> Result<u64, SettingsError> {
        self.revision
            .checked_add(1)
            .ok_or_else(|| SettingsError::Document("settings revision exhausted".to_owned()))
    }

    fn prepare(
        &self,
        document: Map<String, Value>,
        typed: TypedSettings,
    ) -> Result<PreparedSettingsUpdate, SettingsError> {
        self.prepare_against(document, typed, self.persisted_bytes.clone(), None)
    }

    /// Prepares `document` for the commit, against the layers in use or the
    /// new `layers` the commit adopts. A document that changes nothing, with
    /// the file as this manager last wrote it, commits as nothing: the
    /// revision stays and nothing is written.
    fn prepare_against(
        &self,
        mut document: Map<String, Value>,
        typed: TypedSettings,
        expected_disk_bytes: Option<Vec<u8>>,
        layers: Option<DefaultLayers>,
    ) -> Result<PreparedSettingsUpdate, SettingsError> {
        let application_environment = ApplicationEnvironment::from_document(&document)?;
        application_environment.write_to_document(&mut document);
        let unchanged = layers.is_none()
            && expected_disk_bytes == self.persisted_bytes
            && same_but_revision(&document, &self.document);
        if unchanged {
            return Ok(PreparedSettingsUpdate {
                target: self.path.clone(),
                temporary: None,
                document: Map::new(),
                revision: self.revision,
                typed,
                bytes: Vec::new(),
                expected_disk_bytes,
                read_from_disk: false,
                layers: None,
                unchanged: true,
                committed: false,
            });
        }
        let revision = document
            .get("revision")
            .and_then(Value::as_u64)
            .ok_or_else(|| SettingsError::Document("settings revision is missing".to_owned()))?;
        let bytes = disk_bytes(&document, layers.as_ref().unwrap_or(&self.layers))?;
        let temporary = if self.persist_worker.is_some() {
            None
        } else {
            Some(atomic_file::write_temporary_file(&self.path, &bytes, true)?)
        };
        Ok(PreparedSettingsUpdate {
            target: self.path.clone(),
            temporary,
            document,
            revision,
            typed,
            bytes,
            expected_disk_bytes,
            read_from_disk: false,
            layers,
            unchanged: false,
            committed: false,
        })
    }

    fn persist_current(&mut self) -> Result<(), SettingsError> {
        let bytes = disk_bytes(&self.document, &self.layers)?;
        if self.persisted_bytes.as_deref() == Some(bytes.as_slice()) {
            return Ok(());
        }
        commit_bytes_to_disk(&self.path, &bytes, self.persisted_bytes.as_deref())?;
        self.persisted_bytes = Some(bytes);
        Ok(())
    }
}

/// Whose picture the always-on display shows beside the clock.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) enum AlwaysOnPicture {
    /// No choice made: the newest app that offers one.
    #[default]
    Newest,
    /// No app's: the shell shows the wallpaper or the clock alone.
    Shell,
    /// The app with this desktop entry id; without its picture, the clock
    /// alone.
    App(String),
}

impl AlwaysOnPicture {
    /// Whether the always-on surface with this layer namespace may show.
    pub(super) fn allows(&self, namespace: &str) -> bool {
        match self {
            Self::Newest => true,
            Self::Shell => false,
            Self::App(app) => !app.is_empty() && app == namespace,
        }
    }
}

pub(super) struct PreparedSettingsUpdate {
    target: PathBuf,
    temporary: Option<PathBuf>,
    document: Map<String, Value>,
    revision: u64,
    typed: TypedSettings,
    bytes: Vec<u8>,
    expected_disk_bytes: Option<Vec<u8>>,
    /// `expected_disk_bytes` were just read from the file (an external
    /// reload), not taken from what this manager last wrote.
    read_from_disk: bool,
    /// Layers of defaults that changed, adopted with the commit.
    layers: Option<DefaultLayers>,
    /// The update changes nothing: committing it does nothing.
    unchanged: bool,
    committed: bool,
}

impl PreparedSettingsUpdate {
    pub(super) fn keyboard(&self) -> &KeyboardSettings {
        &self.typed.keyboard
    }

    pub(super) fn mouse(&self) -> &MouseSettings {
        &self.typed.mouse
    }

    pub(super) fn touchpad(&self) -> &TouchpadSettings {
        &self.typed.touchpad
    }
}

impl Drop for PreparedSettingsUpdate {
    fn drop(&mut self) {
        if !self.committed
            && let Some(temporary) = &self.temporary
        {
            let _ = fs::remove_file(temporary);
        }
    }
}

struct ParsedSettingsDocument {
    document: Map<String, Value>,
    revision: u64,
    typed: TypedSettings,
    application_environment: ApplicationEnvironment,
    migrated: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum ScrollingLayoutWheelUpDirection {
    #[default]
    Left,
    Right,
}

impl ScrollingLayoutWheelUpDirection {
    fn from_settings_name(value: &str) -> Option<Self> {
        match value {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            _ => None,
        }
    }

    fn settings_name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ScrollingLayoutWheelSettings {
    pub(super) speed: f64,
    pub(super) up_direction: ScrollingLayoutWheelUpDirection,
}

impl Default for ScrollingLayoutWheelSettings {
    fn default() -> Self {
        Self {
            speed: DEFAULT_SCROLLING_LAYOUT_WHEEL_SPEED,
            up_direction: ScrollingLayoutWheelUpDirection::Left,
        }
    }
}

pub(super) const DEFAULT_OFF_WORKSPACE_FRAME_RATE: u32 = 30;
const MAX_OFF_WORKSPACE_FRAME_RATE: u32 = 240;

/// Minimum elapsed time between frame callbacks for an off-workspace window
/// capped at `rate_hz` on an output ticking every `nominal_interval`.
/// Returns `None` when throttling is disabled or the output already refreshes
/// at or below `rate_hz`.
pub(super) fn off_workspace_frame_interval(
    rate_hz: Option<u32>,
    nominal_interval: Duration,
) -> Option<Duration> {
    let hz = rate_hz?;
    let target = Duration::from_nanos(1_000_000_000 / u64::from(hz.max(1)));
    if nominal_interval >= target {
        return None;
    }
    // Subtract half a refresh period so small deadline jitter never skips a
    // target beat (e.g. 30 Hz hits every 2/4/8 ticks on 60/120/240 Hz outputs).
    Some(target.saturating_sub(nominal_interval / 2))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct WorkspaceSettings {
    pub(super) enabled: bool,
    pub(super) count: u8,
    pub(super) switching_orientation: WorkspaceSwitchingOrientation,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum WorkspaceSwitchingOrientation {
    #[default]
    Horizontal,
    Vertical,
}

impl WorkspaceSwitchingOrientation {
    fn from_settings_name(value: &str) -> Option<Self> {
        match value {
            "horizontal" => Some(Self::Horizontal),
            "vertical" => Some(Self::Vertical),
            _ => None,
        }
    }

    fn settings_name(self) -> &'static str {
        match self {
            Self::Horizontal => "horizontal",
            Self::Vertical => "vertical",
        }
    }
}

impl Default for WorkspaceSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            count: DEFAULT_WORKSPACE_COUNT,
            switching_orientation: WorkspaceSwitchingOrientation::Horizontal,
        }
    }
}

/// Rotation stays locked until the user turns automatic rotation on.
fn rotation_lock_enabled(document: &Map<String, Value>) -> Result<bool, SettingsError> {
    let Some(value) = document.get("rotationLock") else {
        return Ok(true);
    };
    let value = value
        .as_object()
        .ok_or_else(|| SettingsError::Document("rotationLock must be an object".to_owned()))?;
    match value.get("enabled") {
        None => Ok(true),
        Some(Value::Bool(enabled)) => Ok(*enabled),
        _ => Err(SettingsError::Document(
            "rotationLock.enabled must be a boolean".to_owned(),
        )),
    }
}

fn rotation_degrees(rotation: OutputTransform) -> u16 {
    match rotation {
        OutputTransform::Rotate90 => 90,
        OutputTransform::Rotate180 => 180,
        OutputTransform::Rotate270 => 270,
        _ => 0,
    }
}

fn parse_rotation_lock(
    document: &Map<String, Value>,
) -> Result<Option<OutputTransform>, SettingsError> {
    let enabled = rotation_lock_enabled(document)?;
    let degrees = document
        .get("rotationLock")
        .and_then(|value| value.get("orientation"));
    let rotation = match degrees {
        None => OutputTransform::Normal,
        Some(value) => match value.as_u64() {
            Some(0) => OutputTransform::Normal,
            Some(90) => OutputTransform::Rotate90,
            Some(180) => OutputTransform::Rotate180,
            Some(270) => OutputTransform::Rotate270,
            _ => {
                return Err(SettingsError::Document(
                    "rotationLock.orientation must be 0, 90, 180 or 270".to_owned(),
                ));
            }
        },
    };
    Ok(enabled.then_some(rotation))
}

fn parse_document(bytes: &[u8]) -> Result<ParsedSettingsDocument, SettingsError> {
    parse_document_map(parse_object(bytes)?)
}

/// A settings file's root object, before any validation of its keys.
fn parse_object(bytes: &[u8]) -> Result<Map<String, Value>, SettingsError> {
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err(SettingsError::Document(format!(
            "settings document exceeds {MAX_SETTINGS_BYTES} bytes"
        )));
    }
    serde_json::from_slice::<Value>(bytes)?
        .as_object()
        .cloned()
        .ok_or_else(|| SettingsError::Document("settings root must be an object".to_owned()))
}

fn parse_document_map(
    mut document: Map<String, Value>,
) -> Result<ParsedSettingsDocument, SettingsError> {
    let version = document
        .get("version")
        .and_then(Value::as_u64)
        .ok_or_else(|| SettingsError::Document("settings version is missing".to_owned()))?;
    if version == 0 || version > SETTINGS_SCHEMA_VERSION {
        return Err(SettingsError::Document(format!(
            "settings version {version} is not supported"
        )));
    }
    let revision = document
        .get("revision")
        .and_then(Value::as_u64)
        .filter(|revision| *revision > 0)
        .unwrap_or(1);
    let keyboard = match document.get("keyboard") {
        Some(value) => serde_json::from_value::<KeyboardSettings>(value.clone())?,
        None => KeyboardSettings::default(),
    };
    keyboard.validate()?;
    let mouse = match document.get("mouse") {
        Some(value) => serde_json::from_value::<MouseSettings>(value.clone())?,
        None => MouseSettings::default(),
    };
    mouse.validate()?;
    let touchpad = match document.get("touchpad") {
        Some(value) => serde_json::from_value::<TouchpadSettings>(value.clone())?,
        None => TouchpadSettings::default(),
    };
    touchpad.validate()?;
    let color = match document.get("color") {
        Some(value) => serde_json::from_value::<ColorSettings>(value.clone())?,
        None => ColorSettings::default(),
    };
    color.validate()?;
    let had_application_environment = document.contains_key("applicationEnvironment");
    let application_environment = ApplicationEnvironment::from_document(&document)?;
    application_environment.write_to_document(&mut document);
    let had_color_scheme_preference = document
        .get("appearance")
        .and_then(Value::as_object)
        .is_some_and(|appearance| appearance.contains_key("colorSchemePreference"));
    let color_scheme_preference = if had_color_scheme_preference {
        parse_color_scheme_preference(&document)?
    } else {
        DesktopColorSchemePreference::PreferDark
    };
    set_color_scheme_preference(&mut document, color_scheme_preference)?;
    let had_allow_client_cursor_surfaces = document
        .get("appearance")
        .and_then(Value::as_object)
        .is_some_and(|appearance| appearance.contains_key("allowClientCursorSurfaces"));
    let allow_client_cursor_surfaces = if had_allow_client_cursor_surfaces {
        parse_allow_client_cursor_surfaces(&document)?
    } else {
        true
    };
    set_allow_client_cursor_surfaces(&mut document, allow_client_cursor_surfaces)?;
    let had_cursor_size = document
        .get("appearance")
        .and_then(Value::as_object)
        .is_some_and(|appearance| appearance.contains_key("cursorSize"));
    let cursor_size = if had_cursor_size {
        parse_cursor_size(&document)?
    } else {
        DEFAULT_CURSOR_SIZE
    };
    set_cursor_size(&mut document, cursor_size)?;
    parse_apps_scale(&document)?;
    let had_window_layout = document
        .get("layout")
        .and_then(Value::as_object)
        .is_some_and(|layout| layout.contains_key("windowLayout"));
    let window_layout = if had_window_layout {
        parse_window_layout_kind(&document)?
    } else {
        WindowLayoutKind::Stacking
    };
    set_window_layout_kind(&mut document, window_layout)?;
    parse_keyboard_resize_step(&document)?;
    let scrolling_layout_default_column_width =
        parse_scrolling_layout_default_column_width(&document)?;
    let had_scrolling_layout_preserve_swap_sizes = document
        .get("layout")
        .and_then(Value::as_object)
        .is_some_and(|layout| layout.contains_key("scrollingLayoutPreserveSwapSizes"));
    let preserve_swap_sizes = if had_scrolling_layout_preserve_swap_sizes {
        parse_scrolling_layout_preserve_swap_sizes(&document)?
    } else {
        true
    };
    set_scrolling_layout_preserve_swap_sizes(&mut document, preserve_swap_sizes)?;
    // A group of layout keys parses as a whole. One a file sets only in part,
    // as a defaults file may, keeps what it sets; the rest is the default.
    let mut wheel_defaults = Map::new();
    set_scrolling_layout_wheel_settings(
        &mut wheel_defaults,
        ScrollingLayoutWheelSettings::default(),
    )?;
    let wheel_filled = fill_layout_group(&mut document, &wheel_defaults)?;
    let mut workspace_defaults = Map::new();
    set_workspace_settings(&mut workspace_defaults, WorkspaceSettings::default())?;
    let workspaces_filled = fill_layout_group(&mut document, &workspace_defaults)?;
    let had_scrolling_layout_wheel_settings = document
        .get("layout")
        .and_then(Value::as_object)
        .is_some_and(|layout| {
            layout.contains_key("scrollingLayoutWheelSpeed")
                && layout.contains_key("scrollingLayoutWheelUpDirection")
        });
    let scrolling_layout_wheel_settings = if had_scrolling_layout_wheel_settings {
        parse_scrolling_layout_wheel_settings(&document)?
    } else {
        ScrollingLayoutWheelSettings::default()
    };
    set_scrolling_layout_wheel_settings(&mut document, scrolling_layout_wheel_settings)?;
    let had_workspace_settings = document
        .get("layout")
        .and_then(Value::as_object)
        .is_some_and(|layout| {
            layout.contains_key("workspacesEnabled")
                && layout.contains_key("workspaceCount")
                && layout.contains_key("workspaceSwitchingOrientation")
        });
    let workspace_settings = if had_workspace_settings {
        parse_workspace_settings(&document)?
    } else {
        WorkspaceSettings::default()
    };
    set_workspace_settings(&mut document, workspace_settings)?;
    let focus_follows_cursor = parse_focus_follows_cursor(&document)?;
    let resize_apps_above_keyboard = parse_resize_apps_above_keyboard(&document)?;
    let automation_protocols = parse_automation_protocols(&document)?;
    let phone_screen_with_monitor = parse_phone_screen_with_monitor(&document)?;
    migrate_idle_timeouts(&mut document);
    let migrated = version != SETTINGS_SCHEMA_VERSION
        || !document.contains_key("revision")
        || !document.contains_key("keyboard")
        || !document.contains_key("mouse")
        || !document.contains_key("touchpad")
        || !had_application_environment
        || !had_color_scheme_preference
        || !had_allow_client_cursor_surfaces
        || !had_cursor_size
        || !had_window_layout
        || !had_scrolling_layout_preserve_swap_sizes
        || !had_scrolling_layout_wheel_settings
        || !had_workspace_settings
        || wheel_filled
        || workspaces_filled;
    document.insert("version".to_owned(), Value::from(SETTINGS_SCHEMA_VERSION));
    document.insert("revision".to_owned(), Value::from(revision));
    document.insert(
        "keyboard".to_owned(),
        serde_json::to_value(&keyboard).expect("validated keyboard settings serialize"),
    );
    document.insert(
        "mouse".to_owned(),
        serde_json::to_value(&mouse).expect("validated mouse settings serialize"),
    );
    document.insert(
        "touchpad".to_owned(),
        serde_json::to_value(&touchpad).expect("validated touchpad settings serialize"),
    );
    document.insert(
        "color".to_owned(),
        serde_json::to_value(&color).expect("validated color settings serialize"),
    );
    let locked_sensor_rotation = parse_rotation_lock(&document)?;
    let (prediction_languages, active_prediction_language) = parse_prediction_languages(&document)?;
    Ok(ParsedSettingsDocument {
        document,
        revision,
        typed: TypedSettings {
            keyboard,
            mouse,
            touchpad,
            color,
            color_scheme_preference,
            allow_client_cursor_surfaces,
            focus_follows_cursor,
            resize_apps_above_keyboard,
            automation_protocols,
            phone_screen_with_monitor,
            window_layout_kind: window_layout,
            scrolling_layout_default_column_width,
            workspace_settings,
            locked_sensor_rotation,
            prediction_languages,
            active_prediction_language,
        },
        application_environment,
        migrated,
    })
}

/// Completes a group of `layout` keys that `document` sets only in part
/// from `defaults` (a document holding the whole group). Whether it did.
fn fill_layout_group(
    document: &mut Map<String, Value>,
    defaults: &Map<String, Value>,
) -> Result<bool, SettingsError> {
    let Some(group) = defaults.get("layout").and_then(Value::as_object) else {
        return Ok(false);
    };
    let Some(layout) = document.get_mut("layout") else {
        return Ok(false);
    };
    let layout = layout
        .as_object_mut()
        .ok_or_else(|| SettingsError::Document("settings layout must be an object".to_owned()))?;
    let present = group.keys().filter(|key| layout.contains_key(*key)).count();
    if present == 0 || present == group.len() {
        return Ok(false);
    }
    for (key, value) in group {
        layout.entry(key.clone()).or_insert_with(|| value.clone());
    }
    Ok(true)
}

fn default_prediction_languages() -> Vec<String> {
    vec!["en".to_owned()]
}

fn is_valid_language_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 16
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn parse_prediction_languages(
    document: &Map<String, Value>,
) -> Result<(Vec<String>, Option<String>), SettingsError> {
    let Some(osk) = document.get("osk") else {
        return Ok((default_prediction_languages(), None));
    };
    let object = osk
        .as_object()
        .ok_or_else(|| SettingsError::Document("settings osk must be an object".to_owned()))?;
    let languages = match object.get("predictionLanguages") {
        None => default_prediction_languages(),
        Some(value) => {
            let array = value.as_array().ok_or_else(|| {
                SettingsError::Document(
                    "settings osk.predictionLanguages must be an array".to_owned(),
                )
            })?;
            if array.len() > 8 {
                return Err(SettingsError::Document(
                    "settings osk.predictionLanguages may contain at most 8 languages".to_owned(),
                ));
            }
            let mut languages = Vec::with_capacity(array.len());
            for entry in array {
                let raw = entry.as_str().ok_or_else(|| {
                    SettingsError::Document(
                        "settings osk.predictionLanguages entries must be strings".to_owned(),
                    )
                })?;
                let code = raw.trim().to_ascii_lowercase();
                if !is_valid_language_code(&code) {
                    return Err(SettingsError::Document(format!(
                        "invalid prediction language code {raw:?}"
                    )));
                }
                if !languages.contains(&code) {
                    languages.push(code);
                }
            }
            languages
        }
    };
    let active = match object.get("activePredictionLanguage") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let raw = value.as_str().ok_or_else(|| {
                SettingsError::Document(
                    "settings osk.activePredictionLanguage must be a string or null".to_owned(),
                )
            })?;
            let code = raw.trim().to_ascii_lowercase();
            if !is_valid_language_code(&code) {
                return Err(SettingsError::Document(format!(
                    "invalid active prediction language code {raw:?}"
                )));
            }
            (languages.len() > 1 && languages.contains(&code)).then_some(code)
        }
    };
    Ok((languages, active))
}

fn default_document(mobile: bool) -> (Map<String, Value>, u64, TypedSettings) {
    let revision = 1;
    let keyboard = KeyboardSettings::default();
    let mouse = MouseSettings::default();
    let touchpad = TouchpadSettings::default();
    let color = ColorSettings::default();
    let color_scheme_preference = DesktopColorSchemePreference::PreferDark;
    let allow_client_cursor_surfaces = true;
    let mut document = Map::new();
    document.insert("version".to_owned(), Value::from(SETTINGS_SCHEMA_VERSION));
    document.insert("revision".to_owned(), Value::from(revision));
    document.insert(
        "keyboard".to_owned(),
        serde_json::to_value(&keyboard).expect("default keyboard settings serialize"),
    );
    document.insert(
        "mouse".to_owned(),
        serde_json::to_value(&mouse).expect("default mouse settings serialize"),
    );
    document.insert(
        "touchpad".to_owned(),
        serde_json::to_value(&touchpad).expect("default touchpad settings serialize"),
    );
    document.insert(
        "color".to_owned(),
        serde_json::to_value(&color).expect("default color settings serialize"),
    );
    ApplicationEnvironment::default().write_to_document(&mut document);
    set_color_scheme_preference(&mut document, color_scheme_preference)
        .expect("default appearance settings serialize");
    set_allow_client_cursor_surfaces(&mut document, allow_client_cursor_surfaces)
        .expect("default cursor surface setting serializes");
    set_cursor_size(&mut document, DEFAULT_CURSOR_SIZE).expect("default cursor size serializes");
    set_window_layout_kind(&mut document, WindowLayoutKind::Stacking)
        .expect("default window layout setting serializes");
    set_scrolling_layout_preserve_swap_sizes(&mut document, true)
        .expect("default scrolling swap setting serializes");
    set_scrolling_layout_wheel_settings(&mut document, ScrollingLayoutWheelSettings::default())
        .expect("default scrolling-layout wheel settings serialize");
    set_workspace_settings(&mut document, WorkspaceSettings::default())
        .expect("default workspace settings serialize");
    // Seed only new documents; existing automatic panel placement stays intact.
    document
        .get_mut("layout")
        .and_then(Value::as_object_mut)
        .expect("default layout is an object")
        .insert("systemBarSide".to_owned(), Value::String("top".to_owned()));
    // Seed glass explicitly so GPUI apps reading settings.json directly match
    // the shell's default transparencyMode before the first shell write.
    document
        .get_mut("appearance")
        .and_then(Value::as_object_mut)
        .expect("default appearance is an object")
        .insert(
            "transparencyMode".to_owned(),
            Value::String("glass".to_owned()),
        );
    seed_mobile_quick_tiles(&mut document);
    if mobile {
        seed_mobile_appearance(&mut document);
        seed_mobile_power(&mut document);
        seed_mobile_apps(&mut document);
    }
    let typed = TypedSettings {
        keyboard,
        mouse,
        touchpad,
        color,
        color_scheme_preference,
        allow_client_cursor_surfaces,
        focus_follows_cursor: false,
        resize_apps_above_keyboard: false,
        automation_protocols: false,
        phone_screen_with_monitor: true,
        window_layout_kind: WindowLayoutKind::Stacking,
        scrolling_layout_default_column_width: DEFAULT_SCROLLING_COLUMN_FRACTION,
        workspace_settings: WorkspaceSettings::default(),
        locked_sensor_rotation: Some(OutputTransform::Normal),
        prediction_languages: default_prediction_languages(),
        active_prediction_language: None,
    };
    (document, revision, typed)
}

/// The mobile shell's tuned look, for new documents only. The shell and the
/// phone apps read it from the file; their own defaults stay the desktop's.
fn seed_mobile_appearance(document: &mut Map<String, Value>) {
    let appearance = document
        .get_mut("appearance")
        .and_then(Value::as_object_mut)
        .expect("default appearance is an object");
    appearance.insert("customAccentColor".to_owned(), Value::from(0xFFD0_BCFF_u32));
    // All three opacities: the shell seeds missing ones from `opacity`.
    appearance.insert(
        "glass".to_owned(),
        serde_json::json!({
            "opacity": 0.2,
            "windowOpacity": 0.5,
            "appPanelOpacity": 0.4,
            "blurSigma": 15.9,
        }),
    );
}

/// A phone's screen goes dark after half a minute, as phones do; a desk's
/// keeps the shell's quarter hour.
fn seed_mobile_power(document: &mut Map<String, Value>) {
    document.insert(
        "power".to_owned(),
        serde_json::json!({"idleDpmsTimeoutSeconds": 30}),
    );
}

/// Apps on a phone or tablet open half again as large as the shell draws: at
/// the shell's own size their text and controls are small for a hand-held
/// screen.
fn seed_mobile_apps(document: &mut Map<String, Value>) {
    document.insert("apps".to_owned(), serde_json::json!({"scale": 1.5}));
}

/// Default mobile quick-settings tile order and visibility, for new documents
/// only: existing users keep either their saved layout or the shell's legacy
/// fallback order.
fn seed_mobile_quick_tiles(document: &mut Map<String, Value>) {
    let layout = serde_json::json!({
        "visible": [
            "builtin:wifi",
            "builtin:bluetooth",
            "builtin:mobile_data",
            "builtin:desktop_mode",
            "builtin:media",
            "builtin:brightness",
            "builtin:volume",
            "builtin:dnd",
            "builtin:silent",
            "builtin:auto_rotate",
            "builtin:screen_recording",
            "builtin:airplane_mode",
            "builtin:power_profile",
            "builtin:flashlight",
            "builtin:trigger_points",
        ],
        "hidden": [
            "builtin:saturation",
        ],
    })
    .to_string();
    document
        .entry("plugins".to_owned())
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .expect("default plugins is an object")
        .insert(
            "denial_desktop.mobile_quick_tiles".to_owned(),
            Value::String(layout),
        );
}

fn parse_color_scheme_preference(
    document: &Map<String, Value>,
) -> Result<DesktopColorSchemePreference, SettingsError> {
    let value = document
        .get("appearance")
        .and_then(Value::as_object)
        .and_then(|appearance| appearance.get("colorSchemePreference"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            SettingsError::Document(
                "appearance.colorSchemePreference is missing or is not a string".to_owned(),
            )
        })?;
    DesktopColorSchemePreference::from_settings_name(value).ok_or_else(|| {
        SettingsError::Document(format!(
            "unsupported appearance.colorSchemePreference {value:?}"
        ))
    })
}

/// Schema 30 counts the idle timeouts in seconds; earlier documents kept
/// whole minutes.
fn migrate_idle_timeouts(document: &mut Map<String, Value>) {
    let Some(power) = document.get_mut("power").and_then(Value::as_object_mut) else {
        return;
    };
    for action in ["Lock", "Dpms", "Suspend"] {
        let minutes = power.remove(&format!("idle{action}TimeoutMinutes"));
        if let Some(minutes) = minutes.as_ref().and_then(Value::as_u64) {
            power
                .entry(format!("idle{action}TimeoutSeconds"))
                .or_insert_with(|| Value::from(minutes.saturating_mul(60)));
        }
    }
}

fn set_color_scheme_preference(
    document: &mut Map<String, Value>,
    preference: DesktopColorSchemePreference,
) -> Result<(), SettingsError> {
    if !document.contains_key("appearance") {
        document.insert("appearance".to_owned(), Value::Object(Map::new()));
    }
    let appearance = document
        .get_mut("appearance")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            SettingsError::Document("settings appearance must be an object".to_owned())
        })?;
    appearance.insert(
        "colorSchemePreference".to_owned(),
        Value::String(preference.settings_name().to_owned()),
    );
    Ok(())
}

fn parse_allow_client_cursor_surfaces(
    document: &Map<String, Value>,
) -> Result<bool, SettingsError> {
    document
        .get("appearance")
        .and_then(Value::as_object)
        .and_then(|appearance| appearance.get("allowClientCursorSurfaces"))
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            SettingsError::Document(
                "appearance.allowClientCursorSurfaces is missing or is not a boolean".to_owned(),
            )
        })
}

fn set_allow_client_cursor_surfaces(
    document: &mut Map<String, Value>,
    allowed: bool,
) -> Result<(), SettingsError> {
    if !document.contains_key("appearance") {
        document.insert("appearance".to_owned(), Value::Object(Map::new()));
    }
    let appearance = document
        .get_mut("appearance")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            SettingsError::Document("settings appearance must be an object".to_owned())
        })?;
    appearance.insert("allowClientCursorSurfaces".to_owned(), Value::Bool(allowed));
    Ok(())
}

fn parse_cursor_size(document: &Map<String, Value>) -> Result<u32, SettingsError> {
    let value = document
        .get("appearance")
        .and_then(Value::as_object)
        .and_then(|appearance| appearance.get("cursorSize"))
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
        .ok_or_else(|| {
            SettingsError::Document(
                "appearance.cursorSize is missing or is not a finite number".to_owned(),
            )
        })?;
    if !(f64::from(MIN_CURSOR_SIZE)..=f64::from(MAX_CURSOR_SIZE)).contains(&value) {
        return Err(SettingsError::Document(format!(
            "appearance.cursorSize must be between {MIN_CURSOR_SIZE} and {MAX_CURSOR_SIZE}"
        )));
    }
    Ok(value.round() as u32)
}

fn parse_apps_scale(document: &Map<String, Value>) -> Result<f64, SettingsError> {
    let Some(value) = document
        .get("apps")
        .and_then(Value::as_object)
        .and_then(|apps| apps.get("scale"))
    else {
        return Ok(1.0);
    };
    value
        .as_f64()
        .filter(|scale| APPS_SCALE.contains(scale))
        .ok_or_else(|| {
            SettingsError::Document(format!(
                "apps.scale must be a number from {} to {}",
                APPS_SCALE.start(),
                APPS_SCALE.end()
            ))
        })
}

fn set_cursor_size(
    document: &mut Map<String, Value>,
    cursor_size: u32,
) -> Result<(), SettingsError> {
    if !document.contains_key("appearance") {
        document.insert("appearance".to_owned(), Value::Object(Map::new()));
    }
    let appearance = document
        .get_mut("appearance")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| {
            SettingsError::Document("settings appearance must be an object".to_owned())
        })?;
    appearance.insert("cursorSize".to_owned(), Value::from(cursor_size));
    Ok(())
}

fn parse_keyboard_resize_step(
    document: &Map<String, Value>,
) -> Result<super::keyboard_resize::ResizeStep, SettingsError> {
    let Some(value) = document
        .get("layout")
        .and_then(Value::as_object)
        .and_then(|layout| layout.get("keyboardResizeStep"))
    else {
        return Ok(super::keyboard_resize::ResizeStep::default());
    };
    value.as_str().and_then(super::keyboard_resize::ResizeStep::parse).ok_or_else(|| {
        SettingsError::Document(
            "layout.keyboardResizeStep must be a positive pixel amount (up to 32768, e.g. \"32px\") or percentage (up to 100%, e.g. \"10%\")".to_owned(),
        )
    })
}

fn parse_scrolling_layout_default_column_width(
    document: &Map<String, Value>,
) -> Result<f64, SettingsError> {
    let Some(value) = document
        .get("layout")
        .and_then(Value::as_object)
        .and_then(|layout| layout.get("scrollingLayoutDefaultColumnWidth"))
    else {
        return Ok(DEFAULT_SCROLLING_COLUMN_FRACTION);
    };
    value
        .as_f64()
        .filter(|width| {
            width.is_finite() && (MIN_SCROLLING_COLUMN_FRACTION..=1.0).contains(width)
        })
        .ok_or_else(|| {
            SettingsError::Document(format!(
                "layout.scrollingLayoutDefaultColumnWidth must be a fraction of the screen from {MIN_SCROLLING_COLUMN_FRACTION} to 1 (e.g. 0.5)"
            ))
        })
}

fn parse_window_layout_kind(
    document: &Map<String, Value>,
) -> Result<WindowLayoutKind, SettingsError> {
    let value = document
        .get("layout")
        .and_then(Value::as_object)
        .and_then(|layout| layout.get("windowLayout"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            SettingsError::Document("layout.windowLayout is missing or is not a string".to_owned())
        })?;
    WindowLayoutKind::from_settings_name(value).ok_or_else(|| {
        SettingsError::Document(format!("unsupported layout.windowLayout {value:?}"))
    })
}

fn set_window_layout_kind(
    document: &mut Map<String, Value>,
    kind: WindowLayoutKind,
) -> Result<(), SettingsError> {
    if !document.contains_key("layout") {
        document.insert("layout".to_owned(), Value::Object(Map::new()));
    }
    let layout = document
        .get_mut("layout")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| SettingsError::Document("settings layout must be an object".to_owned()))?;
    layout.insert(
        "windowLayout".to_owned(),
        Value::String(kind.settings_name().to_owned()),
    );
    Ok(())
}

/// `layout.focusFollowsCursor`: off when absent.
fn parse_focus_follows_cursor(document: &Map<String, Value>) -> Result<bool, SettingsError> {
    match document
        .get("layout")
        .and_then(Value::as_object)
        .and_then(|layout| layout.get("focusFollowsCursor"))
    {
        None => Ok(false),
        Some(value) => value.as_bool().ok_or_else(|| {
            SettingsError::Document("layout.focusFollowsCursor must be a boolean".to_owned())
        }),
    }
}

/// `power.phoneScreenWithMonitor`: on when absent, so the phone's screen
/// turns off beside a monitor only when someone asks for it.
fn parse_phone_screen_with_monitor(document: &Map<String, Value>) -> Result<bool, SettingsError> {
    match document
        .get("power")
        .and_then(Value::as_object)
        .and_then(|power| power.get("phoneScreenWithMonitor"))
    {
        None => Ok(true),
        Some(value) => value.as_bool().ok_or_else(|| {
            SettingsError::Document("power.phoneScreenWithMonitor must be a boolean".to_owned())
        }),
    }
}

/// `osk.resizeApps`: off when absent.
fn parse_resize_apps_above_keyboard(document: &Map<String, Value>) -> Result<bool, SettingsError> {
    match document
        .get("osk")
        .and_then(Value::as_object)
        .and_then(|osk| osk.get("resizeApps"))
    {
        None => Ok(false),
        Some(value) => value
            .as_bool()
            .ok_or_else(|| SettingsError::Document("osk.resizeApps must be a boolean".to_owned())),
    }
}

/// `automation.protocols`: off when absent.
fn parse_automation_protocols(document: &Map<String, Value>) -> Result<bool, SettingsError> {
    match document
        .get("automation")
        .and_then(Value::as_object)
        .and_then(|automation| automation.get("protocols"))
    {
        None => Ok(false),
        Some(value) => value.as_bool().ok_or_else(|| {
            SettingsError::Document("automation.protocols must be a boolean".to_owned())
        }),
    }
}

fn parse_scrolling_layout_preserve_swap_sizes(
    document: &Map<String, Value>,
) -> Result<bool, SettingsError> {
    document
        .get("layout")
        .and_then(Value::as_object)
        .and_then(|layout| layout.get("scrollingLayoutPreserveSwapSizes"))
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            SettingsError::Document(
                "layout.scrollingLayoutPreserveSwapSizes must be a boolean".to_owned(),
            )
        })
}

fn set_scrolling_layout_preserve_swap_sizes(
    document: &mut Map<String, Value>,
    preserve_sizes: bool,
) -> Result<(), SettingsError> {
    let layout = document
        .entry("layout")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| SettingsError::Document("settings layout must be an object".to_owned()))?;
    layout.insert(
        "scrollingLayoutPreserveSwapSizes".to_owned(),
        Value::Bool(preserve_sizes),
    );
    Ok(())
}

fn parse_scrolling_layout_wheel_settings(
    document: &Map<String, Value>,
) -> Result<ScrollingLayoutWheelSettings, SettingsError> {
    let layout = document
        .get("layout")
        .and_then(Value::as_object)
        .ok_or_else(|| SettingsError::Document("settings layout must be an object".to_owned()))?;
    let speed = layout
        .get("scrollingLayoutWheelSpeed")
        .and_then(Value::as_f64)
        .filter(|speed| {
            speed.is_finite()
                && (MIN_SCROLLING_LAYOUT_WHEEL_SPEED..=MAX_SCROLLING_LAYOUT_WHEEL_SPEED)
                    .contains(speed)
        })
        .ok_or_else(|| {
            SettingsError::Document(format!(
                "layout.scrollingLayoutWheelSpeed must be within {MIN_SCROLLING_LAYOUT_WHEEL_SPEED}..={MAX_SCROLLING_LAYOUT_WHEEL_SPEED}"
            ))
        })?;
    let up_direction = layout
        .get("scrollingLayoutWheelUpDirection")
        .and_then(Value::as_str)
        .and_then(ScrollingLayoutWheelUpDirection::from_settings_name)
        .ok_or_else(|| {
            SettingsError::Document(
                "layout.scrollingLayoutWheelUpDirection must be left or right".to_owned(),
            )
        })?;
    Ok(ScrollingLayoutWheelSettings {
        speed,
        up_direction,
    })
}

fn set_scrolling_layout_wheel_settings(
    document: &mut Map<String, Value>,
    settings: ScrollingLayoutWheelSettings,
) -> Result<(), SettingsError> {
    if !document.contains_key("layout") {
        document.insert("layout".to_owned(), Value::Object(Map::new()));
    }
    let layout = document
        .get_mut("layout")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| SettingsError::Document("settings layout must be an object".to_owned()))?;
    layout.insert(
        "scrollingLayoutWheelSpeed".to_owned(),
        Value::from(settings.speed),
    );
    layout.insert(
        "scrollingLayoutWheelUpDirection".to_owned(),
        Value::String(settings.up_direction.settings_name().to_owned()),
    );
    Ok(())
}

fn parse_workspace_settings(
    document: &Map<String, Value>,
) -> Result<WorkspaceSettings, SettingsError> {
    let layout = document
        .get("layout")
        .and_then(Value::as_object)
        .ok_or_else(|| SettingsError::Document("settings layout must be an object".to_owned()))?;
    let enabled = layout
        .get("workspacesEnabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            SettingsError::Document(
                "layout.workspacesEnabled is missing or is not a boolean".to_owned(),
            )
        })?;
    let count = layout
        .get("workspaceCount")
        .and_then(Value::as_u64)
        .and_then(|value| u8::try_from(value).ok())
        .filter(|value| (MIN_WORKSPACE_COUNT..=MAX_WORKSPACE_COUNT).contains(value))
        .ok_or_else(|| {
            SettingsError::Document(format!(
                "layout.workspaceCount must be within {MIN_WORKSPACE_COUNT}..={MAX_WORKSPACE_COUNT}"
            ))
        })?;
    let switching_orientation = layout
        .get("workspaceSwitchingOrientation")
        .and_then(Value::as_str)
        .and_then(WorkspaceSwitchingOrientation::from_settings_name)
        .ok_or_else(|| {
            SettingsError::Document(
                "layout.workspaceSwitchingOrientation must be horizontal or vertical".to_owned(),
            )
        })?;
    Ok(WorkspaceSettings {
        enabled,
        count,
        switching_orientation,
    })
}

fn set_workspace_settings(
    document: &mut Map<String, Value>,
    workspaces: WorkspaceSettings,
) -> Result<(), SettingsError> {
    if !document.contains_key("layout") {
        document.insert("layout".to_owned(), Value::Object(Map::new()));
    }
    let layout = document
        .get_mut("layout")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| SettingsError::Document("settings layout must be an object".to_owned()))?;
    layout.insert(
        "workspacesEnabled".to_owned(),
        Value::Bool(workspaces.enabled),
    );
    layout.insert("workspaceCount".to_owned(), Value::from(workspaces.count));
    layout.insert(
        "workspaceSwitchingOrientation".to_owned(),
        Value::String(workspaces.switching_orientation.settings_name().to_owned()),
    );
    Ok(())
}

fn settings_path() -> Result<PathBuf, SettingsError> {
    let config_home = atomic_file::xdg_dir("XDG_CONFIG_HOME", ".config").ok_or_else(|| {
        SettingsError::Path(
            "cannot resolve settings path: XDG_CONFIG_HOME and HOME are unavailable".to_owned(),
        )
    })?;
    Ok(config_home.join("denial/settings.json"))
}

fn read_settings_file(path: &Path) -> Result<Option<Vec<u8>>, SettingsError> {
    atomic_file::read_regular_file_bounded(path, MAX_SETTINGS_BYTES).map_err(SettingsError::from)
}

/// What the user's file holds for the effective `document`: only what
/// differs from the defaults.
fn disk_bytes(
    document: &Map<String, Value>,
    layers: &DefaultLayers,
) -> Result<Vec<u8>, SettingsError> {
    render_document(&layers.user_part(document))
}

/// The same settings, whatever revision each names.
fn same_but_revision(left: &Map<String, Value>, right: &Map<String, Value>) -> bool {
    left.len() == right.len()
        && left.iter().all(|(key, value)| {
            key == "revision"
                || right
                    .get(key)
                    .is_some_and(|other| system_defaults::same(value, other))
        })
}

fn render_document(document: &Map<String, Value>) -> Result<Vec<u8>, SettingsError> {
    let mut bytes = serde_json::to_vec_pretty(document)?;
    bytes.push(b'\n');
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err(SettingsError::Document(format!(
            "settings document exceeds {MAX_SETTINGS_BYTES} bytes"
        )));
    }
    Ok(bytes)
}

#[path = "settings/system_defaults.rs"]
mod system_defaults;

#[cfg(test)]
#[path = "settings/tests.rs"]
mod tests;
