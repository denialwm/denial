//! The defaults the user's settings are layered over, lowest first:
//!
//! 1. the shell's own, as it declares them in each document it writes
//!    (`shellDefaults`), kept for the next start in the state directory;
//! 2. Denial's own for this profile, phone or desk;
//! 3. the system's: the first `denial/settings.json` in `$XDG_CONFIG_DIRS`,
//!    normally `/etc/xdg/denial/settings.json`, with the same schema as the
//!    user's file.
//!
//! The effective document is the user's file layered over them: objects
//! merge key by key, and any other user value, arrays and `null` included,
//! replaces the default. The user's file holds only what differs from them,
//! plus `version` and `revision`, so a value set back to its default follows
//! the defaults again, and a default that changes reaches everyone who never
//! changed it. A key the defaults set can be changed in the user's file but
//! not removed.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::{
    SETTINGS_SCHEMA_VERSION, SettingsError, parse_document_map, parse_object, read_settings_file,
    rotation_lock_enabled,
};

/// Where the defaults are looked for, in order: `denial/settings.json` in
/// each absolute `$XDG_CONFIG_DIRS` entry, or in `/etc/xdg` when it is unset
/// or empty, as the XDG Base Directory Specification says.
pub(super) fn candidates() -> Vec<PathBuf> {
    let directories = std::env::var_os("XDG_CONFIG_DIRS")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/etc/xdg".into());
    std::env::split_paths(&directories)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join("denial/settings.json"))
        .collect()
}

/// The first defaults file that exists among `candidates`, and its bytes.
pub(super) fn read(candidates: &[PathBuf]) -> Result<Option<(PathBuf, Vec<u8>)>, SettingsError> {
    for path in candidates {
        if let Some(bytes) = read_settings_file(path)? {
            return Ok(Some((path.clone(), bytes)));
        }
    }
    Ok(None)
}

#[derive(Clone, Debug)]
pub(super) struct SystemDefaults {
    pub(super) path: PathBuf,
    pub(super) bytes: Vec<u8>,
    /// The file without what the session owns, completed as deniald
    /// completes any document: the user's document is layered over it and
    /// the user's file compared against it.
    pub(super) complete: Map<String, Value>,
}

impl SystemDefaults {
    pub(super) fn parse(path: &Path, bytes: Vec<u8>) -> Result<Self, SettingsError> {
        let mut layer = parse_object(&bytes)?;
        // The session owns the revision, runtime hardware capability flags,
        // and the live locked orientation.
        layer.remove("revision");
        layer.remove("rotationLockSupported");
        layer.remove("alwaysOnBrightnessSupported");
        layer.remove("alwaysOnBrightnessDefault");
        if let Some(lock) = layer.get_mut("rotationLock").and_then(Value::as_object_mut) {
            lock.remove("orientation");
        }
        layer
            .entry("version")
            .or_insert_with(|| Value::from(SETTINGS_SCHEMA_VERSION));
        let mut complete = parse_document_map(layer.clone())?.document;
        // Without a version, the defaults never make an older user file
        // look current.
        complete.remove("version");
        complete.remove("revision");
        // A missing lock means locked upright: a lock the user left as the
        // defaults have it is not written.
        complete.insert(
            "rotationLock".to_owned(),
            serde_json::json!({
                "enabled": rotation_lock_enabled(&layer)?,
                "orientation": 0,
            }),
        );
        Ok(Self {
            path: path.to_owned(),
            bytes,
            complete,
        })
    }
}

/// Every layer of defaults, and them layered into one `base`.
#[derive(Clone, Debug)]
pub(super) struct DefaultLayers {
    shell: Option<Map<String, Value>>,
    native: Map<String, Value>,
    system: Option<SystemDefaults>,
    base: Map<String, Value>,
}

impl DefaultLayers {
    /// `native` is Denial's complete document for this profile.
    pub(super) fn new(
        shell: Option<Map<String, Value>>,
        mut native: Map<String, Value>,
        system: Option<SystemDefaults>,
    ) -> Self {
        native.remove("version");
        native.remove("revision");
        let mut layers = Self {
            shell,
            native,
            system,
            base: Map::new(),
        };
        layers.base = layers.layered_base();
        layers
    }

    fn layered_base(&self) -> Map<String, Value> {
        let mut base = match &self.shell {
            Some(shell) => layered(shell, &self.native),
            None => self.native.clone(),
        };
        if let Some(system) = &self.system {
            base = layered(&base, &system.complete);
        }
        base
    }

    pub(super) fn shell(&self) -> Option<&Map<String, Value>> {
        self.shell.as_ref()
    }

    pub(super) fn system(&self) -> Option<&SystemDefaults> {
        self.system.as_ref()
    }

    pub(super) fn with_shell(&self, shell: Map<String, Value>) -> Self {
        Self::new(Some(shell), self.native.clone(), self.system.clone())
    }

    pub(super) fn with_system(&self, system: Option<SystemDefaults>) -> Self {
        Self::new(self.shell.clone(), self.native.clone(), system)
    }

    /// The defaults with `user` over them.
    pub(super) fn under(&self, user: &Map<String, Value>) -> Map<String, Value> {
        let mut document = layered(&self.base, user);
        document
            .entry("version")
            .or_insert_with(|| Value::from(SETTINGS_SCHEMA_VERSION));
        document
    }

    /// What the user's file holds for the effective `document`: what differs
    /// from the defaults, and always `version` and `revision`.
    pub(super) fn user_part(&self, document: &Map<String, Value>) -> Map<String, Value> {
        let mut user = difference(document, &self.base);
        for key in ["version", "revision"] {
            if let Some(value) = document.get(key) {
                user.insert(key.to_owned(), value.clone());
            }
        }
        user
    }
}

/// What the shell declares as its own defaults, without what the session
/// owns or the user's input devices: those are never the shell's to default.
pub(super) fn shell_layer(value: Value) -> Result<Map<String, Value>, SettingsError> {
    let Value::Object(mut layer) = value else {
        return Err(SettingsError::Document(
            "shellDefaults must be an object".to_owned(),
        ));
    };
    for key in [
        "version",
        "revision",
        "shellDefaults",
        "rotationLock",
        "rotationLockSupported",
        "alwaysOnBrightnessSupported",
        "alwaysOnBrightnessDefault",
        "keyboard",
        "mouse",
        "touchpad",
        "color",
    ] {
        layer.remove(key);
    }
    Ok(layer)
}

/// `top` over `base`: objects merge key by key, any other value replaces.
pub(super) fn layered(base: &Map<String, Value>, top: &Map<String, Value>) -> Map<String, Value> {
    let mut result = base.clone();
    for (key, value) in top {
        match (result.get_mut(key), value) {
            (Some(Value::Object(under)), Value::Object(over)) => {
                *under = layered(under, over);
            }
            _ => {
                result.insert(key.clone(), value.clone());
            }
        }
    }
    result
}

/// The values of `document` that `base` does not already give, so that
/// `layered(base, difference(document, base))` is `document` again for every
/// key `document` has.
fn difference(document: &Map<String, Value>, base: &Map<String, Value>) -> Map<String, Value> {
    let mut result = Map::new();
    for (key, value) in document {
        match (base.get(key), value) {
            (Some(Value::Object(under)), Value::Object(over)) => {
                let changed = difference(over, under);
                if !changed.is_empty() {
                    result.insert(key.clone(), Value::Object(changed));
                }
            }
            (Some(under), _) if same(under, value) => {}
            _ => {
                result.insert(key.clone(), value.clone());
            }
        }
    }
    result
}

/// JSON equality with numbers compared by value: a hand-written `1` is the
/// shell's `1.0`.
pub(super) fn same(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => match (left.as_i64(), right.as_i64()) {
            (Some(left), Some(right)) => left == right,
            _ => left.as_f64() == right.as_f64(),
        },
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(a, b)| same(a, b))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .all(|(key, value)| right.get(key).is_some_and(|other| same(value, other)))
        }
        _ => left == right,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn objects_merge_and_everything_else_replaces() {
        let base = object(json!({
            "layout": {"a": 1, "list": [1, 2]},
            "env": {"X": "1", "Y": "2"},
            "plain": 3,
        }));
        let top = object(json!({
            "layout": {"list": [3]},
            "env": {"X": null},
            "plain": {"now": "object"},
        }));
        assert_eq!(
            Value::Object(layered(&base, &top)),
            json!({
                "layout": {"a": 1, "list": [3]},
                "env": {"X": null, "Y": "2"},
                "plain": {"now": "object"},
            })
        );
    }

    #[test]
    fn the_difference_keeps_only_changes_and_layers_back() {
        let base = object(json!({
            "apps": {"scale": 1.25},
            "layout": {"workspacesEnabled": true, "extent": 160.0},
            "list": [1, 2],
        }));
        let document = object(json!({
            "apps": {"scale": 1.25},
            "layout": {"workspacesEnabled": false, "extent": 160},
            "list": [1.0, 2.0],
            "new": {"key": "value"},
        }));
        let changes = difference(&document, &base);
        assert_eq!(
            Value::Object(changes.clone()),
            json!({"layout": {"workspacesEnabled": false}, "new": {"key": "value"}})
        );
        let again = layered(&base, &changes);
        for (key, value) in &document {
            assert!(same(&again[key], value), "{key} differs");
        }
    }
}
